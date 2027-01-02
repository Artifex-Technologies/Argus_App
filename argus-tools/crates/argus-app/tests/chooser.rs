//! "Browse…" with the desktop's file chooser: the FileChooser portal, played by a stand-in on a D-Bus daemon of the
//! test's own. That daemon's configuration names no services, so nothing of the real desktop can be started on it.
#![cfg(target_os = "linux")]

mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use argus_app::portal::Bus;
use common::*;
use eframe::egui::Key;
use flipper_fake::FakeFlipper;
use zbus::blocking::{connection::Builder, Connection};
use zbus::fdo::RequestNameFlags;
use zbus::message::Header;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const PORTAL: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";

struct Daemon {
    child: Child,
    address: String,
}

impl Daemon {
    fn start(dir: &Path) -> Daemon {
        let conf = dir.join("bus.conf");
        std::fs::write(
            &conf,
            format!(
                "<busconfig><type>session</type><listen>unix:path={}</listen><auth>EXTERNAL</auth><policy context=\"default\">\
                 <allow send_destination=\"*\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
                dir.join("bus").display()
            ),
        )
        .unwrap();
        let mut child = Command::new("dbus-daemon")
            .arg(format!("--config-file={}", conf.display()))
            .args(["--nofork", "--print-address=1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .expect("dbus-daemon (the package dbus) is needed for this test");
        let mut address = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut address).unwrap();
        Daemon { child, address: address.trim().into() }
    }

    fn connect(&self) -> Connection {
        Builder::address(self.address.as_str()).unwrap().build().unwrap()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A chooser the app asked for.
#[derive(Clone, Debug, Default, PartialEq)]
struct Asked {
    method: &'static str,
    title: String,
    folder: Option<PathBuf>,
    name: Option<String>,
    app: String,
    handle: String,
}

#[derive(Clone, Default)]
struct Seen {
    asked: Arc<Mutex<Vec<Asked>>>,
    closed: Arc<Mutex<Vec<String>>>,
}

struct Chooser(Seen);

impl Chooser {
    fn asked(&self, method: &'static str, header: &Header, title: String, options: &HashMap<String, OwnedValue>) -> OwnedObjectPath {
        let text = |k: &str| options.get(k).map(|v| String::try_from(v.clone()).unwrap());
        let app = header.sender().unwrap().to_string();
        let token = text("handle_token").unwrap();
        let handle = format!("{PATH}/request/{}/{token}", app.trim_start_matches(':').replace('.', "_"));
        let folder = options.get("current_folder").map(|v| {
            let bytes = Vec::<u8>::try_from(v.clone()).unwrap();
            PathBuf::from(String::from_utf8(bytes.strip_suffix(b"\0").expect("it ends in NUL").to_vec()).unwrap())
        });
        self.0.asked.lock().unwrap().push(Asked { method, title, folder, name: text("current_name"), app, handle: handle.clone() });
        handle.try_into().unwrap()
    }
}

#[zbus::interface(name = "org.freedesktop.portal.FileChooser")]
impl Chooser {
    async fn open_file(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(object_server)] server: &zbus::ObjectServer,
        _parent: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> OwnedObjectPath {
        let handle = self.asked("OpenFile", &header, title, &options);
        server.at(&handle, Request(self.0.clone(), handle.to_string())).await.unwrap();
        handle
    }

    async fn save_file(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(object_server)] server: &zbus::ObjectServer,
        _parent: String,
        title: String,
        options: HashMap<String, OwnedValue>,
    ) -> OwnedObjectPath {
        let handle = self.asked("SaveFile", &header, title, &options);
        server.at(&handle, Request(self.0.clone(), handle.to_string())).await.unwrap();
        handle
    }
}

struct Request(Seen, String);

#[zbus::interface(name = "org.freedesktop.portal.Request")]
impl Request {
    fn close(&self) {
        self.0.closed.lock().unwrap().push(self.1.clone());
    }
}

/// The stand-in for the portal.
struct Portal {
    conn: Connection,
    seen: Seen,
}

impl Portal {
    fn start(bus: &Daemon) -> Portal {
        let seen = Seen::default();
        let builder = Builder::address(bus.address.as_str()).unwrap().serve_at(PATH, Chooser(seen.clone())).unwrap();
        Portal { conn: builder.name(PORTAL).unwrap().build().unwrap(), seen }
    }

    fn asked(&self) -> Vec<Asked> {
        self.seen.asked.lock().unwrap().clone()
    }

    fn respond(&self, code: u32, uris: &[String]) {
        respond(&self.conn, self.asked().last().unwrap(), code, uris);
    }
}

fn respond(from: &Connection, to: &Asked, code: u32, uris: &[String]) {
    let results: HashMap<&str, Value> = HashMap::from([("uris", Value::from(uris.to_vec()))]);
    let interface = "org.freedesktop.portal.Request";
    from.emit_signal(Some(to.app.as_str()), to.handle.as_str(), interface, "Response", &(code, results)).unwrap();
}

fn app(name: &str) -> (Harness, Fake, Daemon) {
    let dir = tempdir(name);
    let bus = Daemon::start(&dir);
    let fake = Fake::start(&dir, FakeFlipper::standard());
    let options = Options { portal: Some(Bus::Address(bus.address.clone())), ..Options::default() };
    let mut h = Harness::new(&dir, vec![socket_device(&fake.sock)], options);
    h.wait("the device's name", |h| h.shows("Fakeflip"));
    (h, fake, bus)
}

/// The backup's dialog, its field at `home/backup.tgz`, and "Browse…" clicked.
fn browse_for_a_backup(h: &mut Harness) -> PathBuf {
    h.click("Actions");
    h.click("Back up");
    let file = h.dir.join("home/backup.tgz");
    h.set_field(0, file.to_str().unwrap());
    h.click("Browse…");
    file
}

/// Waits for question number `n`, the window drawing all the time.
fn question(h: &mut Harness, portal: &Portal, n: usize) -> Asked {
    h.wait("the desktop's chooser", |_| portal.asked().len() == n);
    assert!(h.app.chooser_open() && !h.app.picker_open(), "the desktop's, not the app's own");
    portal.asked().pop().unwrap()
}

fn answered(h: &mut Harness) {
    h.wait("the answer", |h| !h.app.chooser_open());
    h.step();
}

#[test]
fn a_dialogs_field_is_filled_by_the_desktops_chooser() {
    let (mut h, _fake, bus) = app("chooser-save");
    let portal = Portal::start(&bus);
    browse_for_a_backup(&mut h);
    let asked = question(&mut h, &portal, 1);
    assert_eq!((asked.method, asked.title.as_str()), ("SaveFile", "Choose where to save"));
    assert_eq!((asked.folder, asked.name.as_deref()), (Some(h.dir.join("home")), Some("backup.tgz")));
    h.step();
    assert!(!h.is_enabled("Browse…"), "one chooser at a time");

    // an answer that is not the portal's is nobody's
    respond(&bus.connect(), portal.asked().last().unwrap(), 0, &["file:///forged.tgz".into()]);
    let chosen = h.dir.join("home/my backups/é.tgz");
    portal.respond(0, &[format!("file://{}/home/my%20backups/%C3%A9.tgz", h.dir.display())]);
    answered(&mut h);
    assert_eq!(h.field_value(0), chosen.to_str().unwrap());
    assert!(h.app.dialog().unwrap().error.is_none() && h.is_enabled("Browse…"));
}

#[test]
fn a_canceled_chooser_changes_nothing() {
    let (mut h, _fake, bus) = app("chooser-cancel");
    let portal = Portal::start(&bus);
    let file = browse_for_a_backup(&mut h);
    // 1: canceled; 2: ended in some other way
    for (n, code) in [(1, 1), (2, 2)] {
        question(&mut h, &portal, n);
        portal.respond(code, &[]);
        answered(&mut h);
        h.settle();
        assert!(!h.app.picker_open(), "the app's own picker doesn't follow");
        assert_eq!(h.field_value(0), file.to_str().unwrap());
        assert!(h.app.dialog().unwrap().error.is_none());
        if n == 1 {
            h.click("Browse…");
        }
    }
}

#[test]
fn an_existing_file_is_not_saved_over_and_said_so_at_once() {
    let (mut h, fake, bus) = app("chooser-exists");
    let portal = Portal::start(&bus);
    browse_for_a_backup(&mut h);
    let old = h.dir.join("home/old.tgz");
    std::fs::write(&old, "kept").unwrap();
    question(&mut h, &portal, 1);
    portal.respond(0, &[format!("file://{}", old.display())]);
    answered(&mut h);
    assert!(h.app.dialog().unwrap().error.as_ref().unwrap().ends_with("old.tgz already exists. Choose another name."));
    h.click("Browse…");
    question(&mut h, &portal, 2);
    portal.respond(0, &[format!("file://{}/home/new.tgz", h.dir.display())]);
    answered(&mut h);
    assert!(h.app.dialog().unwrap().error.is_none(), "a free name takes the message away");
    assert_eq!(std::fs::read(&old).unwrap(), b"kept");
    assert!(fake.changes().is_empty());
}

#[test]
fn the_tools_package_is_opened_from_the_desktops_chooser() {
    let (mut h, _fake, bus) = app("chooser-open");
    let portal = Portal::start(&bus);
    h.click("TOOLS");
    h.click("Browse…");
    let asked = question(&mut h, &portal, 1);
    assert_eq!((asked.method, asked.title.as_str()), ("OpenFile", "Choose a file"));
    assert_eq!((asked.folder, asked.name), (None, None), "the desktop knows where it was last");
    portal.respond(0, &["sftp://elsewhere/update.tgz".into()]);
    answered(&mut h);
    assert!(h.shows("Couldn't use that file. Choose one that's on this computer."));
    h.click("Browse…");
    question(&mut h, &portal, 2);
    portal.respond(0, &[format!("file://{}/home/update.tgz", h.dir.display())]);
    answered(&mut h);
    assert_eq!(h.app.tools_state().package, h.dir.join("home/update.tgz").to_str().unwrap());
    h.click("Browse…");
    assert_eq!(question(&mut h, &portal, 3).folder, Some(h.dir.join("home")));
}

#[test]
fn without_a_portal_the_app_has_its_own_picker() {
    let (mut h, _fake, bus) = app("chooser-none");
    let close = |h: &mut Harness| {
        h.settle();
        h.key(Key::Escape, true);
        h.settle();
        assert_eq!((h.app.picker_open(), h.app.dialog().is_some()), (false, true), "only the picker closed");
    };
    // no portal on the bus
    browse_for_a_backup(&mut h);
    h.wait("the app's own picker", |h| h.app.picker_open());
    assert!(!h.app.chooser_open() && h.shows("Save here"));
    close(&mut h);
    // a portal without a file chooser
    let bare = bus.connect();
    let _ = bare.object_server(); // it says that it has no such method
    bare.request_name(PORTAL).unwrap();
    h.click("Browse…");
    h.wait("the app's own picker", |h| h.app.picker_open());
    close(&mut h);
    bare.release_name(PORTAL).unwrap();
    // one that goes away while its chooser is open
    let portal = Portal::start(&bus);
    h.click("Browse…");
    question(&mut h, &portal, 1);
    drop(portal);
    h.wait("the app's own picker", |h| h.app.picker_open());
    close(&mut h);
    // one whose place another takes meanwhile
    let portal = Portal::start(&bus);
    h.click("Browse…");
    question(&mut h, &portal, 1);
    let next = bus.connect();
    next.request_name_with_flags(PORTAL, RequestNameFlags::ReplaceExisting.into()).unwrap();
    h.wait("the app's own picker", |h| h.app.picker_open());
}

#[test]
fn the_chooser_closes_with_its_dialog() {
    let (mut h, _fake, bus) = app("chooser-closed");
    let portal = Portal::start(&bus);
    browse_for_a_backup(&mut h);
    let first = question(&mut h, &portal, 1);
    h.click("Cancel");
    h.step();
    assert!(!h.app.chooser_open());
    h.wait("the chooser to be closed", |_| *portal.seen.closed.lock().unwrap() == [first.handle.clone()]);

    // a late answer is not the next dialog's
    h.click("Back up");
    let name = h.field_value(0);
    respond(&portal.conn, &first, 0, &["file:///late.tgz".into()]);
    h.settle();
    assert_eq!(h.field_value(0), name);
}

#[test]
fn the_chooser_closes_with_the_tools_window() {
    let (mut h, _fake, bus) = app("chooser-tools-closed");
    let portal = Portal::start(&bus);
    h.click("TOOLS");
    h.click("Browse…");
    let asked = question(&mut h, &portal, 1);
    h.click("TOOLS");
    h.step();
    assert!(!h.app.chooser_open());
    h.wait("the chooser to be closed", |_| *portal.seen.closed.lock().unwrap() == [asked.handle.clone()]);
    // so a dialog can have one
    h.click("Actions");
    h.click("Back up");
    h.click("Browse…");
    assert_eq!(question(&mut h, &portal, 2).method, "SaveFile");
}
