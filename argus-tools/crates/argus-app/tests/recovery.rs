//! Recovery mode against the fake STM32WB55 bootloader (flipper_fake::dfu) on a Unix socket, across the chip's resets:
//! the repair from the update server (flipper_fake::update_server on 127.0.0.1 with the test's CA) and from local files,
//! then the steps on the firmware once the chip has started it (a fake Flipper on another socket that "appears" when
//! the chip boots its firmware), and leaving recovery mode, each behind its dialog (cancelled: not one request reaches
//! the bootloader, nothing is downloaded), damaged files refused before anything is opened, the partial success when
//! the wireless stack is not installed, and a device in recovery mode on USB, which the app cannot reach (nothing
//! starts). No USB, nothing real flashed.

mod common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use argus_app::app::Stage;
use argus_app::discovery::{Found, Kind};
use argus_app::net::Net;
use common::*;
use flipper_fake::dfu::{self, FakeDfu, Faults};
use flipper_fake::update_server::{TestCa, UpdateServer};
use flipper_fake::{FakeFlipper, REGION_FILE, REGION_FILE_WITHOUT_COUNTRY};

struct Bootloader {
    sock: PathBuf,
    stop: Arc<AtomicBool>,
    server: JoinHandle<FakeDfu>,
}

impl Bootloader {
    fn start(dir: &Path, faults: Faults) -> Bootloader {
        let sock = dir.join("dfu.sock");
        let stop = Arc::new(AtomicBool::new(false));
        let (path, flag) = (sock.clone(), stop.clone());
        let server = std::thread::spawn(move || dfu::serve_with_resets(FakeDfu::new(faults), &path, Duration::from_millis(20), &flag));
        while !sock.exists() {
            std::thread::sleep(Duration::from_millis(2));
        }
        Bootloader { sock, stop, server }
    }

    /// The chip across its lives: listed as recovery mode while its bootloader is up, gone during a reset, and as
    /// `firmware` (the fake Flipper's socket) once it has started its firmware.
    fn start_lives(dir: &Path, faults: Faults, devices: Shared, firmware: Found) -> Bootloader {
        let boot = Bootloader::lives_from(dir, faults, devices, firmware, Arc::new(AtomicBool::new(true)));
        while !boot.sock.exists() {
            std::thread::sleep(Duration::from_millis(2));
        }
        boot
    }

    /// The chip's lives, its bootloader appearing whenever `enter` is set (at once, or when the firmware reboots into
    /// it).
    fn lives_from(dir: &Path, faults: Faults, devices: Shared, firmware: Found, enter: Arc<AtomicBool>) -> Bootloader {
        let sock = dir.join("dfu.sock");
        let stop = Arc::new(AtomicBool::new(false));
        let (path, flag) = (sock.clone(), stop.clone());
        let server = std::thread::spawn(move || {
            dfu::serve_lives(FakeDfu::new(faults), &path.clone(), Duration::from_millis(20), &flag, &enter, &mut |life| match life {
                dfu::Life::Bootloader => devices.set(vec![Found { kind: Kind::RecoverySocket(path.clone()) }]),
                dfu::Life::Gone => devices.set(Vec::new()),
                dfu::Life::Firmware => devices.set(vec![firmware.clone()]),
            })
        });
        Bootloader { sock, stop, server }
    }

    fn finish(self) -> FakeDfu {
        self.stop.store(true, Ordering::SeqCst);
        self.server.join().unwrap()
    }
}

/// The made-up update folder of the fake: firmware.dfu, ob.data, radio.bin.
fn files(dir: &Path) -> PathBuf {
    let fw = dir.join("firmware");
    flipper_fake::firmware::write(&fw, false).unwrap();
    fw
}

fn recovery(name: &str, faults: Faults) -> (Harness, Bootloader, PathBuf) {
    let dir = tempdir(name);
    let boot = Bootloader::start(&dir, faults);
    let fw = files(&dir);
    let mut h = Harness::new(&dir, vec![Found { kind: Kind::RecoverySocket(boot.sock.clone()) }], Options::default());
    h.wait("recovery mode", |h| h.has("REPAIR"));
    (h, boot, fw)
}

/// Opens the repair with local files (Actions, "Repair from files…") and names the files.
fn fill(h: &mut Harness, fw: &Path, radio: bool) {
    h.click("Actions");
    h.click("Repair from files…");
    h.set_field(0, fw.join("firmware.dfu").to_str().unwrap());
    h.set_field(1, fw.join("ob.data").to_str().unwrap());
    if radio {
        h.set_field(2, fw.join("radio.bin").to_str().unwrap());
    }
}

/// The wireless stack running, as on a Flipper in normal use.
fn running() -> Faults {
    Faults { fus_model: true, fus: Some([0xFF, 0xFE]), ..Faults::default() }
}

#[test]
fn recovery_mode_shows_and_cancelled_dialogs_send_nothing() {
    let (mut h, boot, fw) = recovery("rec-cancel", running());
    h.settle();
    assert!(h.shows("Recovery mode") && h.shows("socket dfu.sock"));
    assert!(!h.has("Files"), "no file manager in recovery mode");
    h.snapshot("recovery");
    // the main button: the repair from the update server
    h.click("REPAIR");
    assert!(h.shows("Repair your Flipper?") && h.shows_text("from the release channel will be downloaded"));
    h.click("Cancel");
    fill(&mut h, &fw, true);
    h.click("Cancel");
    h.click("Leave recovery mode");
    h.click("Cancel");
    h.settle();
    assert_eq!(h.app.stage(), &Stage::Ready);
    let fake = boot.finish();
    assert!(fake.log.is_empty(), "not one request reached the bootloader: {:?}", fake.log);
    assert_eq!(fake.flash, FakeDfu::new(running()).flash);
}

#[test]
fn a_damaged_firmware_file_is_refused_in_the_dialog() {
    let (mut h, boot, fw) = recovery("rec-damaged", running());
    let bad = fw.join("bad.dfu");
    let mut data = std::fs::read(fw.join("firmware.dfu")).unwrap();
    data[20] ^= 0xff;
    std::fs::write(&bad, data).unwrap();
    fill(&mut h, &fw, false);
    h.set_field(0, bad.to_str().unwrap());
    h.click("Repair");
    h.settle();
    assert!(h.app.dialog().is_some_and(|d| d.error.as_deref().is_some_and(|e| e.contains("firmware file can't be used"))));
    assert!(boot.finish().log.is_empty());
}

#[test]
fn the_repair_writes_the_firmware_across_the_resets() {
    let (mut h, boot, fw) = recovery("rec-repair", running());
    fill(&mut h, &fw, true);
    h.click("Repair");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None }, "a whole repair");
    let fake = boot.finish();
    assert!(fake.booted_firmware, "the chip starts its firmware at the end");
    assert_eq!(fake.fus_commands, [0x52, 0x53], "the wireless stack deleted and installed");
}

#[test]
fn a_wireless_stack_that_is_not_installed_is_a_partial_success() {
    // a FUS stuck in a state the flow does not know: the repair goes on without the wireless stack
    let (mut h, boot, fw) = recovery("rec-partial", Faults { fus_model: true, fus: Some([0x30, 0x02]), ..Faults::default() });
    fill(&mut h, &fw, true);
    h.click("Repair");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    let Stage::Finished { warning: Some(w) } = h.app.stage().clone() else { panic!("{:?}", h.app.stage()) };
    assert!(w.starts_with("Repaired, but couldn't install the wireless stack: "), "{w}");
    h.settle();
    assert!(h.shows("Finished with a warning") && h.shows(&w));
    assert!(h.shows("Finished, but not everything worked. See the warning."));
    h.snapshot("finished-warning");
    assert!(boot.finish().booted_firmware);
}

#[test]
fn leaving_recovery_mode_needs_its_dialog() {
    let (mut h, boot, _fw) = recovery("rec-exit", running());
    h.click("Actions");
    h.click("Leave recovery mode");
    h.click("Leave");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None });
    assert!(boot.finish().left, "the chip left its bootloader");
}

#[test]
fn a_device_in_recovery_mode_on_usb_is_never_reached() {
    let dir = tempdir("rec-usb");
    let fw = files(&dir);
    let mut h = Harness::new(&dir, vec![Found { kind: Kind::RecoveryUsb("1-4".into()) }], Options::default());
    h.wait("recovery mode", |h| h.has("REPAIR"));
    let refused = |h: &Harness| {
        h.app.dialog().is_some_and(|d| d.error.as_deref().is_some_and(|e| e.contains("Recovery mode isn't supported over USB yet")))
    };
    // from the server: refused before anything is fetched
    h.click("REPAIR");
    h.click("Repair");
    h.settle();
    assert!(refused(&h));
    h.click("Cancel");
    fill(&mut h, &fw, false);
    h.click("Repair");
    h.settle();
    assert!(refused(&h));
    assert_eq!(h.app.stage(), &Stage::Ready, "nothing started");
}

fn update_server(dir: &Path, core2_mismatch: bool) -> (UpdateServer, Net) {
    let fw = dir.join("server");
    flipper_fake::firmware::write_with(&fw, false, core2_mismatch).unwrap();
    let ca = TestCa::new();
    let server = UpdateServer::start(&fw, &ca).unwrap();
    let root = ureq::tls::Certificate::from_der(&ca.ca_der).to_owned();
    let client = flipper_updates::fetch::Client::with_roots(vec![root], Duration::from_secs(5));
    let net = Net::new(server.base(), Some(client));
    (server, net)
}

/// The chip in its bootloader, the fake Flipper its firmware becomes (on its own socket, listed once the chip has
/// started it), and the app finding them as they come and go.
fn lives(name: &str, faults: Faults, firmware: FakeFlipper, net: Option<Net>) -> (Harness, Bootloader, Fake) {
    let dir = tempdir(name);
    let fake = Fake::start(&dir, firmware);
    let devices = Shared::default();
    let boot = Bootloader::start_lives(&dir, faults, devices.clone(), socket_device(&fake.sock));
    let mut h = Harness::with_discovery(&dir, Box::new(devices), Options { net, ..Options::default() });
    h.wait("recovery mode", |h| h.has("REPAIR"));
    (h, boot, fake)
}

fn region_1() -> FakeFlipper {
    FakeFlipper::standard().with_region(1)
}

/// The update server of `NAME-srv` names no country from now on (`h` runs in `NAME`).
fn no_country(h: &Harness) {
    let srv = format!("{}-srv", h.dir.file_name().unwrap().to_str().unwrap());
    std::fs::write(h.dir.with_file_name(srv).join("server/bundle"), flipper_fake::firmware::region_bundle(None)).unwrap();
}

/// The warning at the end, shown whole, with CONTINUE whole below it in the card (which ends 13 above the footer).
fn warning(h: &mut Harness) -> String {
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    let Stage::Finished { warning: Some(w) } = h.app.stage().clone() else { panic!("{:?}", h.app.stage()) };
    h.settle();
    let text = h.widgets().into_iter().find(|x| x.label == w).unwrap_or_else(|| panic!("not on screen: {w}")).rect;
    let [button, footer] = ["CONTINUE", "LOGS"].map(|l| h.find(l).expect(l).rect);
    assert!(text.max.y <= button.min.y && button.max.y + 13.0 < footer.min.y, "{text:?}, {button:?}, {footer:?}: {w}");
    w
}

#[test]
fn a_repair_without_a_country_ends_without_region_data_and_says_what_that_means() {
    for (name, region, means) in [
        ("rec-nc1", 1, "the bands built in for Europe and Russia"),
        ("rec-nc4", 4, "its Sub-GHz app won't open and it can't send on any frequency"),
    ] {
        let dir = tempdir(&format!("{name}-srv"));
        let (_server, net) = update_server(&dir, false);
        let (mut h, boot, fake) = lives(name, running(), FakeFlipper::standard().with_region(region), Some(net));
        no_country(&h);
        h.click("REPAIR");
        h.click("Repair");
        let w = warning(&mut h);
        assert!(w.contains("didn't say which country") && w.contains(means) && w.contains("argus-cli --country CC"), "{w}");
        assert!(boot.finish().booted_firmware, "the repair is done");
        let changes = changes(&fake);
        assert!(changes.iter().any(|c| c.contains("StorageWriteRequest /ext/Readme.txt")), "{changes:?}");
        assert!(changes.last().is_some_and(|c| c.contains("SystemRebootRequest")), "{changes:?}");
        fake.wait_ended(1);
        assert_eq!(region_line(&fake.last_dump().unwrap()), None);
    }
}

#[test]
fn the_repair_from_the_server_then_the_steps_on_the_firmware() {
    let dir = tempdir("rec-server-files");
    let (server, net) = update_server(&dir, false);
    let (mut h, boot, fake) = lives("rec-server", running(), region_1(), Some(net));
    h.click("REPAIR");
    h.click("Cancel");
    h.settle();
    assert!(server.requests.lock().unwrap().is_empty(), "nothing is fetched before the dialog is confirmed");
    h.click("REPAIR");
    h.click("Repair");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None }, "{:?}", h.app.stage());
    // the files of the release channel's latest version, the C++ FirmwareHelper's, then the region bundle
    let got = server.requests.lock().unwrap().clone();
    for f in
        ["directory.json", "full-test.dfu", "core2_firmware-test.tgz", "scripts-test.tgz", "resources-test.tgz", "/regions/api/v0/bundle"]
    {
        assert!(got.iter().any(|r| r.contains(f)), "{f} fetched: {got:?}");
    }
    assert!(!got.iter().any(|r| r.contains("update-test.tgz")), "no update package: {got:?}");
    let chip = boot.finish();
    assert!(chip.booted_firmware, "the chip started its firmware");
    assert_eq!(chip.fus_commands, [0x52, 0x53], "the wireless stack deleted and installed");
    assert_ne!(chip.flash, FakeDfu::new(running()).flash, "the firmware is written");
    // on the firmware: the resources onto the card, the region data, a restart last
    let changes = changes(&fake);
    assert!(changes.iter().any(|c| c.contains("StorageWriteRequest /ext/Readme.txt")), "{changes:?}");
    assert!(changes.iter().any(|c| c.contains("StorageWriteRequest /int/.region_data")), "{changes:?}");
    assert!(changes.last().is_some_and(|c| c.contains("SystemRebootRequest")), "{changes:?}");
    h.settle();
    assert!(h.shows("Finished"));
}

#[test]
fn a_damaged_wireless_stack_archive_is_refused_before_the_bootloader_is_opened() {
    let dir = tempdir("rec-core2-files");
    let (_server, net) = update_server(&dir, true);
    let (mut h, boot, fake) = lives("rec-core2", running(), FakeFlipper::standard(), Some(net));
    h.click("REPAIR");
    h.click("Repair");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    let Stage::Error { text, .. } = h.app.stage().clone() else { panic!("{:?}", h.app.stage()) };
    assert!(text.contains("does not match its manifest"), "{text}");
    assert!(boot.finish().log.is_empty(), "not one request reached the bootloader");
    assert_eq!(fake.sessions(), 0);
}

#[test]
fn the_repair_from_files_with_resources_goes_on_to_the_firmware() {
    let (mut h, boot, fake) = lives("rec-files-res", running(), FakeFlipper::standard(), None);
    let fw = files(&h.dir.clone());
    fill(&mut h, &fw, true);
    h.set_field(3, fw.join("flipper-z-any-resources-test.tgz").to_str().unwrap());
    h.click("Repair");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None }, "{:?}", h.app.stage());
    assert!(boot.finish().booted_firmware);
    let changes = changes(&fake);
    // the development region: no region data, and nothing fetched (the test's server address answers nothing)
    assert!(!changes.iter().any(|c| c.contains(".region_data")), "{changes:?}");
    assert!(changes.iter().any(|c| c.contains("StorageWriteRequest /ext/Manifest")), "{changes:?}");
    assert!(changes.last().is_some_and(|c| c.contains("SystemRebootRequest")), "{changes:?}");
}

fn developer(name: &str) -> (Harness, Bootloader, PathBuf) {
    let dir = tempdir(name);
    let boot = Bootloader::start(&dir, running());
    let fw = files(&dir);
    let opts = Options { settings: "developer = true\n".into(), ..Options::default() };
    let mut h = Harness::new(&dir, vec![Found { kind: Kind::RecoverySocket(boot.sock.clone()) }], opts);
    h.wait("recovery mode", |h| h.has("REPAIR"));
    h.click("Developer");
    (h, boot, fw)
}

#[test]
fn the_developer_tab_needs_developer_mode() {
    let (h, boot, _fw) = recovery("dev-hidden", running());
    assert!(!h.shows("Developer"), "no developer tab without developer mode");
    assert!(boot.finish().log.is_empty());
}

#[test]
fn a_running_flipper_on_usb_is_never_rebooted_into_a_bootloader_the_app_cannot_reach() {
    // the firmware on USB would come back as a USB bootloader, which this build cannot reach
    let why = argus_app::recovery::unreachable_from_firmware(&Kind::Serial("/dev/null".into())).unwrap();
    assert!(why.contains("isn't supported over USB yet") && why.contains("Nothing was sent"), "{why}");
    assert_eq!(argus_app::recovery::unreachable_from_firmware(&Kind::Socket("f.sock".into())), None);
}

/// A Flipper running its firmware (the fake on a socket) whose chip turns into its bootloader when the firmware is
/// asked to reboot into DFU, and back into the firmware when the bootloader starts it; the app finds each as it comes.
fn from_firmware(name: &str, faults: Faults, firmware: FakeFlipper, opts: Options) -> (Harness, Bootloader, Fake) {
    let dir = tempdir(name);
    let devices = Shared::default();
    let enter = Arc::new(AtomicBool::new(false));
    let (list, flag) = (devices.clone(), enter.clone());
    let fake = Fake::start_with(&dir, firmware, move |t| {
        use flipper_rpc::proto::pb::main::Content;
        let to_dfu =
            t.left && matches!(t.requests.last().and_then(|m| m.content.as_ref()), Some(Content::SystemRebootRequest(r)) if r.mode == 1);
        if to_dfu {
            list.set(Vec::new());
            flag.store(true, Ordering::SeqCst);
        }
    });
    let firmware = socket_device(&fake.sock);
    devices.set(vec![firmware.clone()]);
    let boot = Bootloader::lives_from(&dir, faults, devices.clone(), firmware, enter);
    let mut h = Harness::with_discovery(&dir, Box::new(devices), opts);
    h.wait("the device", |h| h.shows("Fakeflip"));
    (h, boot, fake)
}

/// The fake's changes without their command ids.
fn changes(fake: &Fake) -> Vec<String> {
    fake.changes().into_iter().map(|c| c.split_once(' ').map(|(_, r)| r.to_string()).unwrap_or(c)).collect()
}

fn developer_mode() -> Options {
    Options { settings: "developer = true\n".into(), ..Options::default() }
}

#[test]
fn the_wireless_stack_install_from_the_running_firmware_reboots_it_first() {
    let (mut h, boot, fake) = from_firmware("dev-fw-radio", running(), FakeFlipper::standard(), developer_mode());
    let fw = files(&h.dir.clone());
    h.click("Developer");
    assert!(h.is_enabled("Install wireless stack") && h.is_enabled("Install FUS"));
    h.click("Install wireless stack");
    assert!(h.shows_text("Your Flipper first restarts into recovery mode."));
    h.set_field(0, fw.join("radio.bin").to_str().unwrap());
    h.click("Cancel");
    h.settle();
    assert_eq!(h.app.stage(), &Stage::Ready);
    assert!(changes(&fake).is_empty(), "cancelled: no reboot");
    h.click("Install wireless stack");
    h.set_field(0, fw.join("radio.bin").to_str().unwrap());
    h.click("Install");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None }, "{:?}", h.app.stage());
    // on the firmware only the reboot into the bootloader (StartRecoveryOperation), then the bootloader's steps
    assert_eq!(changes(&fake), ["SystemRebootRequest mode 1"]);
    // back home: the firmware the chip started is connected again
    h.click("CONTINUE");
    h.wait("the device again", |h| h.app.stage() == &Stage::Ready && h.shows("Fakeflip"));
    let chip = boot.finish();
    assert_eq!(chip.fus_commands, [0x52, 0x53], "deleted and installed, nothing else");
    assert!(chip.booted_firmware, "the OS boot mode at the end: the chip starts its firmware");
    assert!(!chip.erased_pages.is_empty(), "the wireless stack written");
}

#[test]
fn the_fus_install_from_the_running_firmware_writes_at_the_fus_address() {
    let (mut h, boot, fake) = from_firmware("dev-fw-fus", running(), FakeFlipper::standard(), developer_mode());
    let fw = files(&h.dir.clone());
    let image = std::fs::read(fw.join("radio.bin")).unwrap();
    h.click("Developer");
    h.click("Install FUS");
    h.set_field(0, fw.join("radio.bin").to_str().unwrap());
    h.click("Install");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None }, "{:?}", h.app.stage());
    assert_eq!(changes(&fake), ["SystemRebootRequest mode 1"]);
    let chip = boot.finish();
    let at = (flipper_dfu::recovery::FUS_ADDRESS - 0x0800_0000) as usize;
    assert_eq!(&chip.flash[at..at + image.len()], &image[..], "the image at 0x080EC000");
    assert!(chip.booted_firmware);
}

/// A Flipper without SD card on region 1, its wireless stack at 1.`radio_minor`.3.
fn no_card(radio_minor: u32) -> FakeFlipper {
    let mut device = region_1();
    device.sd_card = false;
    for (k, v) in device.devinfo.iter_mut() {
        if k == "radio.stack.minor" {
            *v = radio_minor.to_string();
        }
    }
    device
}

fn legacy(name: &str, faults: Faults, device: FakeFlipper) -> (Harness, Bootloader, Fake, UpdateServer) {
    let dir = tempdir(&format!("{name}-srv"));
    let (server, net) = update_server(&dir, false);
    let (mut h, boot, fake) = from_firmware(name, faults, device, Options { check_updates: true, net: Some(net), ..Options::default() });
    // the fake runs a fork's firmware: the main button installs the release channel's
    h.wait("the install offered", |h| h.has("INSTALL"));
    (h, boot, fake, server)
}

#[test]
fn the_legacy_update_goes_through_the_bootloader_after_its_dialog() {
    let (mut h, boot, fake, server) = legacy("legacy", running(), no_card(17));
    let before = server.requests.lock().unwrap().len();
    h.click("INSTALL");
    assert!(h.shows("Update your Flipper?") && h.shows_text("There's no SD card in your Flipper, so it'll restart into recovery mode"));
    h.click("Cancel");
    h.settle();
    assert_eq!(server.requests.lock().unwrap().len(), before, "nothing fetched before the dialog is confirmed");
    assert!(changes(&fake).is_empty(), "cancelled: nothing changed");
    h.click("INSTALL");
    h.click("Update");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None }, "{:?}", h.app.stage());
    let got = server.requests.lock().unwrap().clone();
    for f in ["full-test.dfu", "core2_firmware-test.tgz", "scripts-test.tgz", "resources-test.tgz", "/regions/api/v0/bundle"] {
        assert!(got.iter().any(|r| r.contains(f)), "{f} fetched: {got:?}");
    }
    let chip = boot.finish();
    assert!(chip.booted_firmware, "the chip started the new firmware");
    assert_ne!(chip.flash, FakeDfu::new(running()).flash, "the firmware is written");
    assert!(chip.fus_commands.is_empty(), "the device's wireless stack is the update's: it stays");
    // on the firmware: /int backed up (reads only), the reboot into DFU; afterwards /int restored, the region data
    // written after it (the fresh data stays), a restart last; nothing on a card it does not have
    let changes = changes(&fake);
    assert_eq!(changes.first().map(String::as_str), Some("SystemRebootRequest mode 1"), "{changes:?}");
    let restored = changes.iter().position(|c| c.starts_with("StorageWriteRequest /int/")).expect("/int restored");
    let region = changes.iter().rposition(|c| c.contains("StorageWriteRequest /int/.region_data")).expect("the region data");
    assert!(restored < region, "{changes:?}");
    assert!(changes.last().is_some_and(|c| c.starts_with("SystemRebootRequest mode 0")), "{changes:?}");
    assert!(!changes.iter().any(|c| c.contains("/ext")), "{changes:?}");
    let kept: Vec<_> = std::fs::read_dir(h.dir.join("data/argus/legacy-backups")).unwrap().collect();
    assert_eq!(kept.len(), 1, "the backup of /int is kept");
    h.settle();
    assert!(h.shows("Finished"));
}

#[test]
fn a_legacy_update_without_its_wireless_stack_is_a_partial_success() {
    // the device's stack 1.9.3 is older than the update's 1.17.3 (it sorts after it as text): it goes on, but the FUS
    // is stuck in a state the flow does not know, so the update goes on without it
    let stuck = Faults { fus_model: true, fus: Some([0x30, 0x02]), ..Faults::default() };
    let (mut h, boot, fake, _server) = legacy("legacy-partial", stuck, no_card(9));
    h.click("INSTALL");
    h.click("Update");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    let Stage::Finished { warning: Some(w) } = h.app.stage().clone() else { panic!("{:?}", h.app.stage()) };
    assert!(w.starts_with("Updated, but couldn't install the wireless stack: "), "{w}");
    h.settle();
    assert!(h.shows("Finished with a warning") && h.shows(&w));
    assert!(h.shows("Finished, but not everything worked. See the warning."));
    h.click("LOGS");
    h.settle();
    assert!(h.shows_text("The wireless stack 1.17.3 will be installed (your Flipper has: 1.9.3)"));
    // the plan is not repeated as the result: the warning says what happened to the stack
    assert!(h.shows_text("was installed and is starting.") && !h.shows_text("is starting. The wireless stack"));
    assert!(boot.finish().booted_firmware);
    assert!(changes(&fake).last().is_some_and(|c| c.starts_with("SystemRebootRequest mode 0")));
}

#[test]
fn a_legacy_update_with_its_wireless_stack_says_it_was_installed() {
    let (mut h, boot, _fake, _server) = legacy("legacy-stack", Faults { fus_model: true, ..Faults::default() }, no_card(9));
    h.click("INSTALL");
    h.click("Update");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None }, "{:?}", h.app.stage());
    assert!(!boot.finish().fus_commands.is_empty(), "the stack is written");
    h.settle();
    h.click("LOGS");
    h.settle();
    assert!(h.shows_text("was installed and is starting. The wireless stack was installed too."));
}

/// A legacy update with this device while the server names no country: the warning at the end, the fake's changes and
/// its files.
fn legacy_without_a_country(name: &str, faults: Faults, device: FakeFlipper) -> (String, Vec<String>, String, Harness) {
    let (mut h, boot, fake, _server) = legacy(name, faults, device);
    no_country(&h);
    h.click("INSTALL");
    h.click("Update");
    let w = warning(&mut h);
    assert!(boot.finish().booted_firmware, "the update is done");
    fake.wait_ended(2);
    let changes = changes(&fake);
    assert!(changes.iter().any(|c| c.starts_with("StorageWriteRequest /int/sub/deep.txt")), "/int restored: {changes:?}");
    assert!(changes.last().is_some_and(|c| c.starts_with("SystemRebootRequest mode 0")), "{changes:?}");
    (w, changes, fake.last_dump().unwrap(), h)
}

#[test]
fn a_legacy_update_without_a_country_brings_back_only_a_good_region_file() {
    let writes = |changes: &[String]| changes.iter().filter(|c| c.contains("StorageWriteRequest /int/.region_data")).count();
    // the backup's good one is what the device has
    let (w, changes, dump, _) = legacy_without_a_country("leg-nc1", running(), no_card(17).with_old_region_data());
    assert!(w.contains("didn't say which country") && w.contains("has the region data from the backup"), "{w}");
    assert_eq!((writes(&changes), region_line(&dump)), (1, region_with(REGION_FILE).as_deref()));
    // one without a country stays out and is named
    let device = no_card(17).with_region_file(REGION_FILE_WITHOUT_COUNTRY);
    let (w, changes, _, mut h) = legacy_without_a_country("leg-nc2", running(), device);
    assert!(w.contains("the backup has no country either") && w.contains("the bands built in for Europe and Russia"), "{w}");
    assert_eq!(writes(&changes), 0, "{changes:?}");
    h.click("LOGS");
    h.settle();
    assert!(h.shows_text("Not restored from the backup: /int/.region_data"));
}

/// Two things to say at once, here with the longest texts: neither hides the other, nor CONTINUE.
#[test]
fn a_legacy_update_without_wireless_stack_and_country_says_both() {
    let refused = Faults { fail_write_at: Some(0x080D_4000), ..running() };
    let (w, _, dump, _) = legacy_without_a_country("leg-both", refused, no_card(9).with_region(4));
    assert!(w.contains("couldn't install the wireless stack: ") && w.contains("didn't say which country"), "{w}");
    assert_eq!(region_line(&dump), None);
}

#[test]
fn the_wireless_stack_install_needs_its_dialog() {
    let (mut h, boot, fw) = developer("dev-radio");
    h.settle();
    h.snapshot("developer");
    h.click("Install wireless stack");
    assert!(h.shows("Install wireless stack?") && h.shows("This can break your Flipper."));
    h.set_field(0, fw.join("radio.bin").to_str().unwrap());
    h.click("Cancel");
    h.settle();
    assert_eq!(h.app.stage(), &Stage::Ready);
    h.click("Install wireless stack");
    h.set_field(0, fw.join("radio.bin").to_str().unwrap());
    h.click("Install");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None }, "{:?}", h.app.stage());
    let chip = boot.finish();
    assert_eq!(chip.fus_commands, [0x52, 0x53], "deleted and installed, nothing else");
    assert!(chip.booted_firmware, "the OS boot mode at the end: the chip starts its firmware");
}

#[test]
fn the_fus_install_writes_at_the_fus_address_after_its_dialog() {
    let (mut h, boot, fw) = developer("dev-fus");
    let image = std::fs::read(fw.join("radio.bin")).unwrap();
    h.click("Install FUS");
    assert!(h.shows("Install FUS?") && h.shows_text("0x080EC000"));
    h.set_field(0, fw.join("radio.bin").to_str().unwrap());
    h.click("Cancel");
    h.settle();
    h.click("Install FUS");
    // an empty file is refused in the dialog
    let empty = h.dir.join("home/empty.bin");
    std::fs::write(&empty, b"").unwrap();
    h.set_field(0, empty.to_str().unwrap());
    h.click("Install");
    h.settle();
    assert!(h.app.dialog().is_some_and(|d| d.error.as_deref().is_some_and(|e| e.contains("is empty"))));
    h.set_field(0, fw.join("radio.bin").to_str().unwrap());
    h.click("Install");
    h.wait("the end", |h| matches!(h.app.stage(), Stage::Finished { .. } | Stage::Error { .. }));
    assert_eq!(h.app.stage(), &Stage::Finished { warning: None }, "{:?}", h.app.stage());
    let chip = boot.finish();
    let at = (flipper_dfu::recovery::FUS_ADDRESS - 0x0800_0000) as usize;
    assert_eq!(&chip.flash[at..at + image.len()], &image[..], "the image at 0x080EC000");
    assert!(chip.booted_firmware);
}
