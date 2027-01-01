//! One connected Flipper: a worker thread owns its RPC session (`flipper_rpc::Session`) and does what the UI asks, one
//! command at a time, as the C++ app's operation queue does. Between commands it keeps the screen stream open while the
//! UI wants it, and otherwise asks the protobuf version once a second to notice an unplugged device (the C++ app learns
//! it from USB hot-plug). Everything the worker learns goes back to the UI as an [`Event`], followed by a repaint
//! request, so an idle window does no work.
//!
//! The worker only ever opens the device it was handed ([`crate::discovery::Found`]); it never looks for one. Commands
//! that change the device are sent only after the UI's confirmation dialog was answered (see `app.rs`); the worker
//! itself does not ask.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use argus_api::bridge::Bridge;
use argus_api::device::{Note, PullRequest};
use flipper_rpc::assets;
use flipper_rpc::ops::{Entry, InfoSource};
use flipper_rpc::proto::pb_gui::{InputKey, InputType};
use flipper_rpc::restore::BackupArchive;
use flipper_rpc::screen::Frame;
use flipper_rpc::transport::{SerialTransport, Transport};
use flipper_rpc::{RpcError, Session};
use flipper_updates::region::Region;

use crate::app::size_text;
use crate::discovery::{Found, Kind};

/// After a reboot, factory reset or update the device leaves; this long is waited for it to go.
const GONE_WAIT: Duration = Duration::from_secs(5);
/// How long one poll for a screen frame waits before the worker looks at its commands again.
const FRAME_POLL: Duration = Duration::from_millis(40);
/// The idle keepalive.
const KEEPALIVE: Duration = Duration::from_secs(1);

/// What the app shows of a device: the C++ `DeviceInfo` as `VCPDeviceInfoHelper` fills it (without setting the clock,
/// which the C++ app does on every connection).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: String,
    pub firmware_version: String,
    pub firmware_commit: String,
    pub firmware_branch: String,
    /// `dd-MM-yyyy`, as the device reports it.
    pub build_date: String,
    /// `firmware.origin.fork`: "Official", or a fork such as "Argus".
    pub fork: String,
    /// "12.f7b9c6" (version, target, body, connect), as the Qt app shows it.
    pub hardware: String,
    pub region: u32,
    /// "1.17.3", empty when the radio is not alive.
    pub radio_version: String,
    pub stack_type: i32,
    pub sd_present: bool,
    /// Percent free on the SD card (rounded down, as the C++ app).
    pub sd_free: u64,
    pub assets_installed: bool,
    pub protobuf: (u32, u32),
    /// Every key the device reported, in its order.
    pub pairs: Vec<(String, String)>,
}

impl DeviceInfo {
    fn get(&self, dotted: &str) -> String {
        let legacy = dotted.replace('.', "_");
        self.pairs.iter().find(|(k, _)| *k == dotted || *k == legacy).map(|(_, v)| v.clone()).unwrap_or_default()
    }

    /// Builds the information from the device's pairs (`devinfo`, or the old request's underscore keys).
    pub fn from_pairs(pairs: Vec<(String, String)>, source: InfoSource, protobuf: (u32, u32)) -> DeviceInfo {
        let mut d = DeviceInfo { pairs, protobuf, ..DeviceInfo::default() };
        d.name = d.get("hardware.name");
        d.firmware_version = d.get("firmware.version");
        d.firmware_commit = d.get("firmware.commit.hash");
        d.firmware_branch = match source {
            InfoSource::Property => d.get("firmware.branch.name"),
            _ => d.get("firmware.branch"),
        };
        d.build_date = d.get("firmware.build.date");
        d.fork = d.get("firmware.origin.fork");
        d.hardware =
            format!("{}.f{}b{}c{}", d.get("hardware.ver"), d.get("hardware.target"), d.get("hardware.body"), d.get("hardware.connect"));
        d.region = assets::builtin_region(&d.pairs).or_else(|| d.get("hardware.region").parse().ok()).unwrap_or(0);
        if d.get("radio.alive") == "true" {
            d.radio_version = format!("{}.{}.{}", d.get("radio.stack.major"), d.get("radio.stack.minor"), d.get("radio.stack.sub"));
            d.stack_type = d.get("radio.stack.type").parse().unwrap_or(0);
        }
        d
    }

    /// The firmware line of the info pane: the commit on the dev branch, else the version.
    pub fn firmware_shown(&self) -> &str {
        if self.firmware_branch == "dev" {
            &self.firmware_commit
        } else {
            &self.firmware_version
        }
    }
}

/// The C++ helper's steps without the clock: protobuf version, device information, SD card space, `/ext/Manifest`.
pub fn read_info<T: Transport>(s: &mut Session<T>) -> Result<DeviceInfo, RpcError> {
    let version = s.protobuf_version()?;
    let (source, pairs) = s.device_info(version)?;
    let mut d = DeviceInfo::from_pairs(pairs, source, version);
    if d.name.is_empty() {
        return Err(RpcError::Unexpected("the device information names no device".into()));
    }
    match s.storage_info("/ext")? {
        Some(space) if space.total > 0 => {
            d.sd_present = true;
            d.sd_free = space.free.saturating_mul(100) / space.total;
            d.assets_installed = s.storage_stat("/ext/Manifest")?.is_some();
        }
        _ => {}
    }
    Ok(d)
}

/// What the busy screen says, by operation (the Qt `UpdateOverlay` titles).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Backup,
    Restore,
    Erase,
    Update,
    Pull,
    Push,
    Mkdir,
    Remove,
    Rename,
    Captures,
    Repair,
    /// Leaving recovery mode.
    Exit,
    /// The developer tab's installs (recovery mode).
    Radio,
    Fus,
}

impl Op {
    pub fn title(self) -> &'static str {
        match self {
            Op::Backup => "Backing up your Flipper",
            Op::Restore => "Restoring your Flipper",
            Op::Erase => "Erasing your Flipper",
            Op::Update => "Updating your Flipper",
            Op::Repair => "Repairing your Flipper",
            Op::Exit => "Leaving recovery mode",
            Op::Radio => "Installing the wireless stack",
            Op::Fus => "Installing the FUS",
            Op::Pull => "Downloading",
            Op::Push => "Uploading",
            Op::Mkdir => "Creating the folder",
            Op::Remove => "Deleting",
            Op::Rename => "Renaming",
            Op::Captures => "Pulling captures",
        }
    }

    /// Operations that take the whole window (the Qt app's update overlay); file operations and capture pulls do not.
    pub fn is_big(self) -> bool {
        matches!(self, Op::Backup | Op::Restore | Op::Erase | Op::Update | Op::Repair | Op::Exit | Op::Radio | Op::Fus)
    }
}

/// An update, ready to go: the package (already read and checked) and the region data (fetched before, or why not).
pub struct UpdateJob {
    pub package: flipper_rpc::update::UpdatePackage,
    /// `None`: the device is of the development region and needs none.
    pub region: Option<Result<Region, String>>,
}

/// The steps on the firmware side after a repair (the C++ `FullRepairOperation`'s last steps, `argus-cli recovery
/// repair --resources --port`): the region data made first (for a device not of the development region, from the
/// update server, before anything changes), then the resources onto the SD card, the region data, a restart.
pub struct FinishJob {
    /// The operation these steps end (the repair, or the legacy update).
    pub op: Op,
    pub finish: crate::recovery::Finish,
    /// The device's built-in region.
    pub region: u32,
    pub net: crate::net::Net,
}

pub enum Cmd {
    Refresh,
    List(String),
    /// The UI wants the screen stream on or off.
    Screen(bool),
    Input(InputKey, InputType),
    Pull {
        remote: String,
        local: PathBuf,
    },
    Push {
        local: PathBuf,
        remote_dir: String,
    },
    Mkdir(String),
    Remove {
        path: String,
        recursive: bool,
    },
    Rename {
        from: String,
        to: String,
    },
    Backup(PathBuf),
    Restore(PathBuf),
    Erase,
    Update(Box<UpdateJob>),
    Finish(Box<FinishJob>),
    /// The first part of an operation that goes on in the bootloader (the developer tab's installs, the legacy update;
    /// the C++ `StartRecoveryOperation`): `/int` backed up into `backup` first when given (a new file), then a reboot
    /// into the bootloader. The device leaves; the app waits for its bootloader.
    ToBootloader {
        op: Op,
        backup: Option<PathBuf>,
    },
    /// A job of the tools window on the session (it sends its own result and wakes the UI).
    Run(Box<dyn FnOnce(&mut crate::tools::Sess) + Send>),
    /// A capture pull into the shared datastore, asked for by the bridge (the console or the Sarina API); its steps go
    /// back as notes the bridge logs.
    Captures {
        request: PullRequest,
        notes: Sender<Note>,
    },
    Disconnect,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub summary: String,
    /// A partial success (`DeviceState::warningString`).
    pub warning: Option<String>,
}

pub enum Event {
    Connected(DeviceInfo),
    Info(DeviceInfo),
    Listing {
        path: String,
        result: Result<Vec<Entry>, String>,
    },
    Frame(Frame),
    Done {
        op: Op,
        result: Result<Outcome, String>,
    },
    /// The session ended: the device left (reboot, update, unplug) or broke.
    Gone(String),
    /// The device could not be opened or did not answer the handshake.
    Failed(String),
}

pub type Waker = Arc<dyn Fn() + Send + Sync>;

/// The UI's end of a worker.
pub struct Worker {
    tx: Sender<Cmd>,
    pub rx: Receiver<Event>,
    join: Option<JoinHandle<()>>,
}

impl Worker {
    /// Opens `found` on a new thread and starts its session. `bridge` is the console's, for capture pulls.
    pub fn spawn(found: Found, timeout: Duration, bridge: Arc<Mutex<Bridge>>, waker: Waker) -> Worker {
        let (tx, crx) = mpsc::channel();
        let (etx, rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name("argus-device".into())
            .spawn(move || run(found, timeout, crx, etx, bridge, waker))
            .expect("spawn the device worker");
        Worker { tx, rx, join: Some(join) }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.tx.send(cmd);
    }

    /// The device for the bridge (the console and the Sarina API): pulls it asks for run on this worker, between the
    /// UI's own commands, and each step wakes the UI. The app detaches it when the worker reports the device gone.
    pub fn api_device(&self, name: String, waker: Waker) -> argus_api::device::Device {
        let tx = self.tx.clone();
        argus_api::device::Device::external(name, move |request, notes| {
            let sent = tx.send(Cmd::Captures { request, notes }).is_ok();
            waker();
            sent
        })
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Disconnect);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

/// Opens the transport `found` names: a serial port (checked to be a character device first) or a Unix socket.
pub fn open(found: &Found, timeout: Duration) -> Result<Box<dyn Transport>, String> {
    use std::os::unix::fs::FileTypeExt;
    match &found.kind {
        Kind::Serial(p) => {
            let ft = std::fs::metadata(p).map_err(|e| not_opened(p, &e))?.file_type();
            if !ft.is_char_device() {
                return Err(format!("{} isn't a serial port.", p.display()));
            }
            Ok(Box::new(SerialTransport::open(p, timeout).map_err(|e| not_opened(p, &e))?))
        }
        Kind::Socket(p) => {
            let ft = std::fs::metadata(p).map_err(|e| not_opened(p, &e))?.file_type();
            if !ft.is_socket() {
                return Err(format!("{} isn't a socket.", p.display()));
            }
            Ok(Box::new(std::os::unix::net::UnixStream::connect(p).map_err(|e| not_opened(p, &e))?))
        }
        Kind::RecoveryUsb(_) | Kind::RecoverySocket(_) => Err("Your Flipper is in recovery mode. Repair it from the Actions tab.".into()),
    }
}

/// "1 file", "3 files".
pub fn count(n: u64, what: &str) -> String {
    format!("{n} {what}{}", if n == 1 { "" } else { "s" })
}

/// Why a local file could not be used, without the system's error number.
pub fn why(e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => "there's no such file or folder".into(),
        ErrorKind::PermissionDenied => "you don't have permission".into(),
        ErrorKind::AlreadyExists => "it's already there".into(),
        ErrorKind::StorageFull => "your disk is full".into(),
        _ => {
            let text = e.to_string();
            text.split(" (os error").next().unwrap_or(&text).to_string()
        }
    }
}

pub fn not_opened(path: &Path, e: &std::io::Error) -> String {
    format!("Couldn't open {}: {}.", path.display(), why(e))
}

/// A library's error ("not a complete gzip stream") as a sentence of its own. A path or an address at its start keeps its
/// first letter.
pub fn sentence(text: &str) -> String {
    let plain = text.split(' ').next().is_some_and(|w| w.chars().all(|c| c.is_ascii_alphabetic() || c == '-'));
    let mut chars = text.chars();
    let first = chars.next().map(|c| if plain { c.to_ascii_uppercase() } else { c });
    let end = if text.ends_with(['.', '!', '?']) { "" } else { "." };
    first.into_iter().chain(chars).chain(end.chars()).collect()
}

/// What went wrong on the device, in the app's words. The error's own text stays as it is for the event log and the
/// Sarina API, which the C++ app writes the same way.
pub fn say(e: &RpcError) -> String {
    use flipper_rpc::proto::pb::CommandStatus::*;
    match e {
        RpcError::Io(e) => format!("The connection to your Flipper was lost: {}.", why(e)),
        RpcError::Timeout(_) => "Your Flipper isn't responding.".into(),
        RpcError::Closed(_) | RpcError::Broken => "The connection to your Flipper was lost.".into(),
        RpcError::Handshake(_) => "Your Flipper didn't answer as expected. Unplug it, plug it in again, and try again.".into(),
        RpcError::Device(s) => match s {
            Error => "Your Flipper reported an error, but not which one.".into(),
            ErrorNotImplemented | ErrorStorageNotImplemented => "The firmware on your Flipper doesn't support this.".into(),
            ErrorBusy => "Your Flipper is busy. Try again in a moment.".into(),
            ErrorContinuousCommandInterrupted => "The transfer was interrupted.".into(),
            ErrorStorageNotReady => "The storage isn't ready. Check the SD card.".into(),
            ErrorStorageExist => "There's already a file or folder with that name.".into(),
            ErrorStorageNotExist => "There's no such file or folder on your Flipper.".into(),
            ErrorStorageDenied => "Your Flipper doesn't allow that for this file or folder.".into(),
            ErrorStorageInvalidName => "Your Flipper doesn't accept that name.".into(),
            ErrorStorageAlreadyOpen => "The file or folder is in use on your Flipper.".into(),
            ErrorStorageDirNotEmpty => "The folder isn't empty.".into(),
            ErrorAppSystemLocked => "An app is open on your Flipper. Close it and try again.".into(),
            other => format!("Your Flipper reported an error: {}.", flipper_rpc::session::status_text(*other)),
        },
        RpcError::UnknownStatus(n) => format!("Your Flipper reported an unknown error ({n})."),
        RpcError::Frame(_) | RpcError::Unexpected(_) => format!("Your Flipper sent something unexpected: {e}."),
        RpcError::Limit(m) | RpcError::Invalid(m) | RpcError::Local(m) => sentence(m),
    }
}

/// A local file to send: a regular file (a FIFO or device would hang or never end), at most `max` bytes.
pub fn read_local(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| not_opened(path, &e))?;
    if !meta.is_file() {
        return Err(format!("{} isn't a normal file.", path.display()));
    }
    if meta.len() > max {
        return Err(format!("{} is too large. Files here can be up to {}.", path.display(), size_text(max)));
    }
    let mut data = Vec::new();
    std::fs::File::open(path).and_then(|f| f.take(max + 1).read_to_end(&mut data)).map_err(|e| not_opened(path, &e))?;
    Ok(data)
}

/// A name for a new file or folder on the device: what the Qt app's editor accepts (printable ASCII), without `/`, and
/// not `.` or `..`.
pub fn valid_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." {
        return Err("Enter a name.".into());
    }
    if !name.bytes().all(|b| (0x20..0x7f).contains(&b)) || name.contains('/') || name.contains('\\') {
        return Err("Use only English letters, digits, spaces, and symbols other than / and \\.".into());
    }
    if name.len() > 255 {
        return Err("Use a name with up to 255 characters.".into());
    }
    Ok(())
}

/// `dir/name` on the device.
pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn run(found: Found, timeout: Duration, rx: Receiver<Cmd>, tx: Sender<Event>, bridge: Arc<Mutex<Bridge>>, waker: Waker) {
    let send = |e: Event| {
        let _ = tx.send(e);
        waker();
    };
    let io = match open(&found, timeout) {
        Ok(io) => io,
        Err(e) => return send(Event::Failed(e)),
    };
    let mut s = match Session::start(io, timeout) {
        Ok(s) => s,
        Err(e) => return send(Event::Failed(say(&e))),
    };
    match read_info(&mut s) {
        Ok(info) => send(Event::Connected(info)),
        Err(e) => return send(Event::Failed(format!("Couldn't read the information on your Flipper. {}", say(&e)))),
    }
    let mut want_stream = false;
    let mut streaming = false;
    let mut last_alive = Instant::now();
    loop {
        if want_stream != streaming {
            let r = if want_stream { s.screen_start() } else { s.screen_stop() };
            if let Err(e) = r {
                return send(Event::Gone(e.to_string()));
            }
            streaming = want_stream;
        }
        let cmd = if streaming {
            match rx.try_recv() {
                Ok(c) => c,
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {
                    match s.next_screen_frame(FRAME_POLL) {
                        Ok(Some(f)) => send(Event::Frame(f)),
                        Ok(None) => {}
                        Err(e) => return send(Event::Gone(e.to_string())),
                    }
                    continue;
                }
            }
        } else {
            match rx.recv_timeout(KEEPALIVE.saturating_sub(last_alive.elapsed())) {
                Ok(c) => c,
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => {
                    last_alive = Instant::now();
                    if let Err(e) = s.protobuf_version() {
                        return send(Event::Gone(e.to_string()));
                    }
                    continue;
                }
            }
        };
        match cmd {
            Cmd::Disconnect => {
                if streaming {
                    let _ = s.screen_stop();
                }
                return;
            }
            Cmd::Screen(on) => want_stream = on,
            Cmd::Input(key, kind) => {
                if let Err(e) = s.gui_input(key, kind) {
                    if !matches!(e, RpcError::Device(_)) {
                        return send(Event::Gone(e.to_string()));
                    }
                }
            }
            other => {
                // every other request runs with the stream stopped, as the C++ app pauses its streamer
                if streaming {
                    if let Err(e) = s.screen_stop() {
                        return send(Event::Gone(e.to_string()));
                    }
                    streaming = false;
                }
                if let Cmd::Run(job) = other {
                    job(&mut s);
                    last_alive = Instant::now();
                    continue;
                }
                let (event, left) = handle(&mut s, other, &bridge, &waker);
                let broken = matches!(&event, Some(Event::Listing { result: Err(_), .. }) | Some(Event::Done { result: Err(_), .. }))
                    && s.protobuf_version().is_err();
                if let Some(e) = event {
                    send(e);
                }
                if let Some(why) = left {
                    s.wait_until_gone(GONE_WAIT);
                    return send(Event::Gone(why));
                }
                if broken {
                    return send(Event::Gone("the device stopped answering".into()));
                }
                last_alive = Instant::now();
            }
        }
    }
}

fn done(op: Op, r: Result<String, String>) -> Option<Event> {
    done_with(op, r, None)
}

fn done_with(op: Op, r: Result<String, String>, warning: Option<String>) -> Option<Event> {
    Some(Event::Done { op, result: r.map(|summary| Outcome { summary, warning }) })
}

/// The warning when nobody named a country and no region data was written: `so` says what the device has now.
fn no_country(so: &str) -> String {
    format!(
        "The update server didn't say which country you're in, so {so}. To choose one, run argus-cli --country CC region \
         .region_data (CC: two letters, such as DE), upload that file to Internal flash by typing its path, and restart your \
         Flipper."
    )
}

/// What a restore leaves out of this backup, and why.
fn left_out(archive: &BackupArchive) -> Option<String> {
    (!archive.left_out.is_empty()).then(|| {
        format!(
            "Not restored from the backup: {}. It names no country your Flipper can use, and \
             that could make your Flipper crash every time it starts.",
            archive.left_out.join(", ")
        )
    })
}

/// Runs one command; returns the event to send and, when the device leaves after it, why.
fn handle<T: Transport>(s: &mut Session<T>, cmd: Cmd, bridge: &Arc<Mutex<Bridge>>, waker: &Waker) -> (Option<Event>, Option<String>) {
    let err = |e: RpcError| say(&e);
    match cmd {
        Cmd::Refresh => match read_info(s) {
            Ok(i) => (Some(Event::Info(i)), None),
            Err(e) => (Some(Event::Gone(e.to_string())), None),
        },
        Cmd::List(path) => {
            let result = s.storage_list(&path).map_err(err);
            (Some(Event::Listing { path, result }), None)
        }
        Cmd::Pull { remote, local } => {
            let r = s.pull(&remote, &local, &flipper_rpc::transfer::Limits::default()).map_err(err).map(|r| {
                let refused = match r.refused.len() {
                    0 => String::new(),
                    n => format!(". Left out {} with a name that can't be saved", count(n as u64, "item")),
                };
                format!("Downloaded {} ({}) to {}{refused}", count(r.files, "file"), size_text(r.bytes), local.display())
            });
            (done(Op::Pull, r), None)
        }
        Cmd::Push { local, remote_dir } => {
            let r = (|| {
                let name = local
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or("The name of this file can't be used. Rename it and try again.")?
                    .to_string();
                valid_name(&name)?;
                let data = read_local(&local, flipper_rpc::write::MAX_WRITE as u64)?;
                let remote = join(&remote_dir, &name);
                s.storage_write(&remote, &data).map_err(err)?;
                Ok(format!("Uploaded {name} ({}) to {remote_dir}", size_text(data.len() as u64)))
            })();
            (done(Op::Push, r), None)
        }
        Cmd::Mkdir(path) => (done(Op::Mkdir, s.storage_mkdir(&path).map_err(err).map(|_| format!("Created {path}"))), None),
        Cmd::Remove { path, recursive } => {
            (done(Op::Remove, s.storage_remove(&path, recursive).map_err(err).map(|_| format!("Deleted {path}"))), None)
        }
        Cmd::Rename { from, to } => {
            (done(Op::Rename, s.storage_rename(&from, &to).map_err(err).map(|_| format!("Renamed {from} to {to}"))), None)
        }
        Cmd::Backup(out) => {
            let r = s
                .backup(&out, &flipper_rpc::transfer::Limits::backup(), now_secs())
                .map_err(err)
                .map(|r| format!("Backed up {} ({}) to {}", count(r.files, "file"), size_text(r.bytes), out.display()));
            (done(Op::Backup, r), None)
        }
        Cmd::Restore(file) => {
            // checked whole before anything is sent; a refused archive changes nothing on the device
            let archive = match std::fs::File::open(&file).map_err(|e| not_opened(&file, &e)).and_then(|f| {
                flipper_rpc::restore::read_backup(std::io::BufReader::new(f), &flipper_rpc::restore::ArchiveLimits::default())
                    .map_err(|e| format!("This backup can't be used: {}.", e.0))
            }) {
                Ok(a) => a,
                Err(e) => return (done(Op::Restore, Err(e)), None),
            };
            match s.restore(&archive) {
                Ok(r) => {
                    // as the C++ app: the device restarts to load the restored settings
                    let rebooted = s.system_reboot(flipper_rpc::write::RebootMode::Os);
                    let summary = format!("Restored {} ({})", count(r.files, "file"), size_text(r.bytes));
                    match rebooted {
                        Ok(()) => (done_with(Op::Restore, Ok(summary), left_out(&archive)), Some("the device restarts".into())),
                        Err(e) => (
                            done(
                                Op::Restore,
                                Err(format!(
                                    "{summary}, but your Flipper couldn't restart. {} Restart it to use the restored settings.",
                                    say(&e)
                                )),
                            ),
                            None,
                        ),
                    }
                }
                Err(e) => (done(Op::Restore, Err(say(&e))), None),
            }
        }
        Cmd::Erase => match s.factory_reset() {
            Ok(()) => (done(Op::Erase, Ok("Your Flipper was erased and is restarting".into())), Some("the device restarts".into())),
            Err(e) => (done(Op::Erase, Err(say(&e))), None),
        },
        Cmd::Update(job) => {
            // as the C++ FullUpdateOperation: the region data first; a failure there is reported and the update goes on
            let mut notes = Vec::new();
            let mut warning = None;
            match &job.region {
                None => {}
                Some(Ok(Region::NoCountry)) => warning = Some(no_country("your Flipper keeps the region data it has")),
                Some(Ok(Region::Data(d))) => {
                    if let Err(e) = s.storage_write(assets::REGION_DATA_PATH, &d.bytes) {
                        if !matches!(e, RpcError::Device(_)) {
                            return (done(Op::Update, Err(say(&e))), None);
                        }
                        notes.push(format!("Couldn't write the region data. {}", say(&e)));
                    }
                }
                Some(Err(e)) => notes.push(format!("Couldn't get the region data. {e}")),
            }
            match s.update(&job.package) {
                Ok(r) => {
                    let mut summary = format!(
                        "Sent {} ({}, {} already there). Your Flipper is installing the update.",
                        count(r.files_sent, "file"),
                        size_text(r.bytes),
                        r.files_kept
                    );
                    for n in notes {
                        summary.push(' ');
                        summary.push_str(&n);
                    }
                    (done_with(Op::Update, Ok(summary), warning), Some("the device restarts into its updater".into()))
                }
                Err(e) => (done(Op::Update, Err(say(&e))), None),
            }
        }
        Cmd::Finish(job) => {
            let FinishJob { op, finish, region, net } = *job;
            let region_data = match (region, finish.region_data) {
                (0, _) => None,
                (_, Some(r)) => Some(r),
                (_, None) => match net.region() {
                    Ok(r) => Some(r),
                    Err(e) => {
                        let text = format!("The firmware was installed, but not the region data and the files on the SD card. {e}");
                        return (done(op, Err(text)), None);
                    }
                },
            };
            let restore = finish.restore.as_ref();
            let (bytes, warning) = match &region_data {
                None => (None, None),
                Some(Region::Data(d)) => (Some(d.bytes.as_slice()), None),
                // the job is done all the same
                Some(Region::NoCountry) if restore.is_some_and(BackupArchive::has_region_data) => {
                    (None, Some(no_country("your Flipper has the region data from the backup")))
                }
                Some(Region::NoCountry) => {
                    let without = assets::without_region_data(region);
                    let so = if restore.and_then(left_out).is_some() {
                        format!(
                            "no region data was written (the backup has no country either). If your Flipper has none from before, {without}"
                        )
                    } else {
                        format!("no region data was written. If your Flipper has none from before, {without}")
                    };
                    (None, Some(no_country(&so)))
                }
            };
            match s.finish_install(&finish.bundle, bytes, restore) {
                Ok((r, restored)) => {
                    let summary = format!(
                        "Copied {} to the SD card ({}, {} removed){}{}, then restarted your Flipper{}",
                        count(r.files_written as u64, "file"),
                        size_text(r.bytes),
                        r.removed,
                        restored.map(|x| format!(", restored the internal flash ({})", count(x.files, "file"))).unwrap_or_default(),
                        if bytes.is_some() { ", wrote the region data" } else { "" },
                        restore.and_then(left_out).map(|l| format!(". {l}")).unwrap_or_default()
                    );
                    (done_with(op, Ok(summary), warning), Some("the device restarts".into()))
                }
                Err(e) => (done(op, Err(format!("The firmware was installed, but the steps after it didn't finish. {}", say(&e)))), None),
            }
        }
        Cmd::ToBootloader { op, backup } => {
            if let Some(out) = &backup {
                if let Some(dir) = out.parent() {
                    if let Err(e) = std::fs::create_dir_all(dir) {
                        return (
                            done(op, Err(format!("Couldn't create {}: {}. Nothing was changed on your Flipper.", dir.display(), why(&e)))),
                            None,
                        );
                    }
                }
                if let Err(e) = s.backup(out, &flipper_rpc::transfer::Limits::backup(), now_secs()) {
                    return (
                        done(op, Err(format!("Couldn't back up the internal flash. {} Nothing was changed on your Flipper.", say(&e)))),
                        None,
                    );
                }
            }
            match s.system_reboot(flipper_rpc::write::RebootMode::Dfu) {
                Ok(()) => (None, Some("the device restarts into its bootloader".into())),
                Err(e) => (done(op, Err(format!("Couldn't restart your Flipper into recovery mode. {}", say(&e)))), None),
            }
        }
        Cmd::Captures { request, notes } => {
            let path = bridge.lock().unwrap_or_else(|e| e.into_inner()).datastore_path().to_string();
            let mut summary = String::new();
            let r = argus_api::device::pull(s, Path::new(&path), &request, &mut |n| {
                if let Note::Event(_, _, msg, _) = &n {
                    summary.clone_from(msg);
                }
                let _ = notes.send(n);
                waker();
            });
            // the pull's last line ("Pulled ...: n new, ...") is its summary; a device that stopped answering ends it
            (done(Op::Captures, r.map(|_| summary).map_err(err)), None)
        }
        Cmd::Disconnect | Cmd::Screen(_) | Cmd::Input(..) | Cmd::Run(_) => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_are_sentences_a_person_can_act_on() {
        let status = |s| say(&RpcError::Device(s));
        use flipper_rpc::proto::pb::CommandStatus;
        assert_eq!(status(CommandStatus::ErrorStorageExist), "There's already a file or folder with that name.");
        assert_eq!(status(CommandStatus::ErrorInvalidParameters), "Your Flipper reported an error: Invalid parameters.");
        assert_eq!(say(&RpcError::Timeout("the prompt")), "Your Flipper isn't responding.");
        assert_eq!(say(&RpcError::Limit("the image is empty".into())), "The image is empty.");
        // a path keeps its first letter, and a sentence its own period
        assert_eq!(sentence("badge.nfc isn't a normal file."), "badge.nfc isn't a normal file.");
        assert_eq!(why(&std::io::Error::from_raw_os_error(21)), "Is a directory");
        assert_eq!((count(1, "file"), count(0, "file")), ("1 file".into(), "0 files".into()));
    }

    #[test]
    fn device_information_reads_both_key_styles() {
        let fake = flipper_fake::FakeFlipper::standard();
        let d = DeviceInfo::from_pairs(fake.devinfo.clone(), InfoSource::Property, (0, 25));
        assert_eq!(d.name, "Fakeflip");
        assert_eq!(d.hardware, "12.f7b9c6");
        assert_eq!(d.radio_version, "1.17.3");
        assert_eq!(d.stack_type, 3);
        assert_eq!(d.firmware_shown(), "ARG-1.5.1r2");
        let old = DeviceInfo::from_pairs(fake.legacy_info.clone(), InfoSource::Legacy, (0, 13));
        assert_eq!((old.name.as_str(), old.firmware_branch.as_str(), old.radio_version.as_str()), ("Fakeflip", "dev", ""));
    }

    #[test]
    fn names_for_the_device_are_checked() {
        assert!(valid_name("notes.txt").is_ok());
        for bad in ["", ".", "..", "a/b", "a\\b", "caf\u{e9}", "tab\there"] {
            assert!(valid_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(join("/ext", "a"), "/ext/a");
        assert_eq!(join("/", "ext"), "/ext");
    }
}
