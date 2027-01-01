//! The pictures of the app in `docs/screenshots/` (the README's and the website's), taken again with
//!
//! ```sh
//! cargo test --locked -p argus-app --test screenshots -- --ignored
//! ```
//!
//! The app runs headless as in every other test here and is drawn at two pixels per point. The device is the fake
//! Flipper on a pseudo-terminal, reached as a serial port the way a Flipper on USB is; no real port is looked for or
//! opened. Everything on it is made up; its screen is the main menu of Argus firmware (`screens/main-menu.pbm` says
//! where it comes from).

mod common;

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use argus_app::discovery::{Found, Kind};
use argus_app::net::Net;
use common::*;
use eframe::egui::Event;
use flipper_fake::update_server::{TestCa, UpdateServer};
use flipper_fake::{FakeFlipper, Node};

const MAIN_MENU: &str = include_str!("screens/main-menu.pbm");
const APP: &[u8] = include_bytes!("../../../tests/fixtures/snake_game.fap");

/// A plain PBM picture (P1) of the Flipper's size as a screen frame: byte `y / 8 * 128 + x`, bit `y % 8`.
fn frame(pbm: &str) -> Vec<u8> {
    let mut lines = pbm.lines().filter(|l| !l.starts_with('#'));
    assert_eq!((lines.next(), lines.next()), (Some("P1"), Some("128 64")));
    let pixels: Vec<bool> = lines.flat_map(|l| l.bytes()).map(|b| b == b'1').collect();
    assert_eq!(pixels.len(), 128 * 64);
    let mut data = vec![0; 1024];
    for (i, _) in pixels.iter().enumerate().filter(|(_, dark)| **dark) {
        let (x, y) = (i % 128, i / 128);
        data[y / 8 * 128 + x] |= 1 << (y % 8);
    }
    data
}

/// An infrared remote whose buttons are NEC codes.
fn remote(address: u8, buttons: &[&str]) -> Vec<u8> {
    let mut out = String::from("Filetype: IR signals file\nVersion: 1\n");
    for (i, name) in buttons.iter().enumerate() {
        out += &format!("# \nname: {name}\ntype: parsed\nprotocol: NEC\naddress: {address:02X} 00 00 00\ncommand: {i:02X} 00 00 00\n");
    }
    out.into_bytes()
}

/// A fixed-code Sub-GHz key.
fn sub(key: u8) -> Vec<u8> {
    format!(
        "Filetype: Flipper SubGhz Key File\nVersion: 1\nFrequency: 433920000\nPreset: FuriHalSubGhzPresetOok650Async\n\
         Protocol: Princeton\nBit: 24\nKey: 00 00 00 00 00 00 00 {key:02X}\nTE: 400\n"
    )
    .into_bytes()
}

/// The snake game's file, built for the firmware API `major`.2.
fn app(major: u8) -> Vec<u8> {
    let mut fap = APP.to_vec();
    let manifest = fap.windows(4).position(|w| w == b"HDGR").expect("the app's manifest");
    fap[manifest + 10] = major;
    fap
}

/// The files on the made-up device's card.
fn card() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("/ext/Manifest", vec![b'\n'; 48_213]),
        ("/ext/apps/Games/snake_game.fap", app(88)),
        ("/ext/apps/Games/tetris_game.fap", app(88)),
        ("/ext/apps/Media/metronome.fap", app(88)),
        ("/ext/apps/Media/music_player.fap", app(87)),
        ("/ext/apps/Tools/calculator.fap", app(88)),
        ("/ext/apps/Tools/text_viewer.fap", app(88)),
        ("/ext/apps/Tools/unit_converter.fap", app(88)),
        (
            "/ext/ibutton/Locker_key.ibtn",
            b"Filetype: Flipper iButton key\nVersion: 2\nProtocol: DS1990\nRom Data: 01 00 00 00 00 00 00 00\n".to_vec(),
        ),
        ("/ext/infrared/assets/tv.ir", remote(0, &["Power", "Vol_up", "Vol_dn", "Ch_next", "Ch_prev", "Mute"])),
        ("/ext/infrared/Bedroom_fan.ir", remote(1, &["Power", "Speed_up", "Speed_dn", "Timer", "Swing", "Mode"])),
        ("/ext/infrared/LED_strip.ir", remote(2, &["On", "Off", "Brighter", "Dimmer", "Red", "Green", "Blue", "White", "Fade"])),
        ("/ext/infrared/Living_room_TV.ir", remote(4, &["Power", "Vol_up", "Vol_dn", "Ch_next", "Ch_prev", "Mute", "Input", "Menu"])),
        ("/ext/infrared/Projector.ir", remote(3, &["Power", "Input", "Menu", "Zoom", "Freeze"])),
        ("/ext/infrared/Soundbar.ir", remote(5, &["Power", "Vol_up", "Vol_dn", "Mute", "Bass_up", "Bass_dn", "Input"])),
        ("/ext/lfrfid/Spare_tag.rfid", b"Filetype: Flipper RFID key\nVersion: 1\nKey type: EM4100\nData: 00 00 00 00 01\n".to_vec()),
        (
            "/ext/nfc/Sticker_NTAG215.nfc",
            b"Filetype: Flipper NFC device\nVersion: 4\nDevice type: NTAG/Ultralight\nUID: 04 00 00 00 00 00 00\nATQA: 00 44\nSAK: 00\n"
                .to_vec(),
        ),
        ("/ext/subghz/Ceiling_light.sub", sub(1)),
        ("/ext/subghz/Doorbell.sub", sub(2)),
        ("/ext/subghz/Weather_station.sub", sub(3)),
    ]
}

fn device() -> FakeFlipper {
    let mut nodes: Vec<Node> = ["/int", "/ext", "/ext/apps_data", "/ext/dolphin", "/ext/update"].map(folder).into();
    let contents: Vec<(String, Vec<u8>)> = card().into_iter().map(|(path, data)| (path.to_string(), data)).collect();
    for (path, data) in &contents {
        for (at, _) in path.match_indices('/').skip(1) {
            if !nodes.iter().any(|n| n.path == path[..at]) {
                nodes.push(folder(&path[..at]));
            }
        }
        nodes.push(Node { path: path.clone(), dir: false, size: data.len() as u32 });
    }
    let mut fake = FakeFlipper { screen: Some(frame(MAIN_MENU)), nodes, contents, ..FakeFlipper::standard() };
    for (key, value) in fake.devinfo.iter_mut() {
        match key.as_str() {
            "hardware.name" => *value = "Puffin".into(),
            "firmware.version" | "firmware.branch.name" => *value = "ARG-1.5.1r3".into(),
            "firmware.build.date" => *value = "10-11-2026".into(),
            _ => {}
        }
    }
    fake
}

fn folder(path: &str) -> Node {
    Node { path: path.into(), dir: true, size: 0 }
}

/// Serves `fake` on a pseudo-terminal and lists it as a serial port. The app shows a port by its path, so `dir` gets a
/// link named as Linux names a Flipper's port and becomes the working directory: the app shows `ttyACM0` (for a real
/// one `/dev/ttyACM0`) and opens the pseudo-terminal.
fn on_usb(dir: &Path, fake: FakeFlipper) -> Found {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || flipper_fake::pty::serve_pty(&fake, 1, |name| tx.send(PathBuf::from(name)).unwrap()));
    let pty = rx.recv().expect("a pseudo-terminal");
    assert!(pty.starts_with("/dev/pts"), "{}", pty.display());
    std::os::unix::fs::symlink(pty, dir.join("ttyACM0")).unwrap();
    std::env::set_current_dir(dir).unwrap();
    Found { kind: Kind::Serial("ttyACM0".into()) }
}

/// The local update server, offering the official release that Argus firmware is based on.
fn update_server(dir: &Path) -> (UpdateServer, Net) {
    let fw = dir.join("firmware");
    flipper_fake::firmware::write(&fw, false).unwrap();
    let directory = std::fs::read_to_string(fw.join("directory.json")).unwrap();
    std::fs::write(fw.join("directory.json"), directory.replace("9.9.9", "1.5.1")).unwrap();
    let ca = TestCa::new();
    let server = UpdateServer::start(&fw, &ca).unwrap();
    let root = ureq::tls::Certificate::from_der(&ca.ca_der).to_owned();
    let client = flipper_updates::fetch::Client::with_roots(vec![root], Duration::from_secs(5));
    let net = Net::new(server.base(), Some(client));
    (server, net)
}

/// Writes the window as `docs/screenshots/NAME.png`, the pointer out of it.
fn picture(h: &mut Harness, name: &str) {
    h.push_event(Event::PointerGone);
    h.settle();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../docs/screenshots");
    std::fs::create_dir_all(&dir).unwrap();
    let img = h.render();
    assert_eq!(img.size, [1720, 1000]);
    write_png(&dir.join(format!("{name}.png")), &img);
}

/// Waits for the tools' job to end, and for it to have gone well.
fn done(h: &mut Harness) {
    h.wait("the tools' job", |h| h.app.tools_state().busy.is_none());
    h.step();
    assert!(!matches!(h.app.tools_state().message, Some(Err(_))), "{:?}", h.app.tools_state().message);
}

/// Shows only the captures that match `query`.
fn search(h: &mut Harness, query: &str) {
    h.set_field(0, query);
    h.click("Search");
    done(h);
}

/// Clicks the capture's row (`KIND  NAME  [TAGS]`), which explains it on the right.
fn select_capture(h: &mut Harness, name: &str) {
    let row = h.widgets().into_iter().find(|w| w.label.contains(&format!("  {name}  "))).expect("the capture's row").label;
    h.click(&row);
    done(h);
}

#[test]
#[ignore = "writes docs/screenshots"]
fn the_pictures_in_docs_are_taken() {
    let dir = tempdir("screenshots");
    let (_server, net) = update_server(&dir);
    let device = on_usb(&dir, device());
    let mut h = Harness::new(&dir, vec![device], Options { check_updates: true, net: Some(net), ..Options::default() });
    h.scale = 2.0;
    h.wait("the device, its screen and the update check", |h| h.shows("Puffin") && h.has("Open the screen") && h.has("INSTALL"));
    picture(&mut h, "home");

    h.click("Open the screen");
    picture(&mut h, "screen");
    h.click("Back");
    h.settle();

    h.click("Files");
    h.wait("the storages", |h| h.has("SD card"));
    h.double_click("SD card");
    h.wait("the card", |h| h.has("infrared"));
    h.double_click("infrared");
    h.wait("the remotes", |h| h.has("Living_room_TV.ir"));
    h.click("Living_room_TV.ir");
    picture(&mut h, "files");

    h.click("TOOLS");
    h.click("Check-up");
    h.click("Check the apps on the SD card");
    done(&mut h);
    picture(&mut h, "apps");

    h.click("Captures");
    h.click("Read from the SD card");
    done(&mut h);
    for (name, tags) in [
        ("Locker_key", "home"),
        ("Living_room_TV", "home, living-room"),
        ("Soundbar", "home, living-room"),
        ("Sticker_NTAG215", "home, desk"),
        ("Spare_tag", "home"),
        ("Doorbell", "home, front-door"),
    ] {
        search(&mut h, name);
        select_capture(&mut h, name);
        h.set_field(1, tags);
        h.click("Add tags");
        done(&mut h);
    }
    search(&mut h, "tag:home");
    select_capture(&mut h, "Living_room_TV");
    picture(&mut h, "captures");
}
