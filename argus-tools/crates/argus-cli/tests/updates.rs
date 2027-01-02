//! argus-cli's update server commands and the region data of every command that writes it (`update`, `recovery
//! finish`, `repair` and `legacy-update`, `restore`, `push`), against the local fake update server (flipper-fake's
//! `update_server`: HTTPS on 127.0.0.1 with a CA made for the test, trusted through `SSL_CERT_FILE`), the fake Flipper
//! and the fake bootloader on Unix sockets. No other host is ever contacted.

use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use flipper_fake::archives::{gzip, standard_int, tar, Raw};
use flipper_fake::dfu::{self, FakeDfu, Faults};
use flipper_fake::firmware::region_bundle;
use flipper_fake::update_server::{TestCa, UpdateServer};
use flipper_fake::{FakeFlipper, REGION_FILE, REGION_FILE_WITHOUT_COUNTRY};
use md5::{Digest as _, Md5};
use serde_json::Value;

const BIN: &str = env!("CARGO_BIN_EXE_argus-cli");

fn tempdir() -> PathBuf {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("u{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct Setup {
    dir: PathBuf,
    server: UpdateServer,
    ca: PathBuf,
}

fn setup() -> Setup {
    let dir = tempdir();
    let fw = dir.join("fw");
    flipper_fake::firmware::write(&fw, false).unwrap();
    let ca = TestCa::new();
    let server = UpdateServer::start(&fw, &ca).unwrap();
    let ca_file = dir.join("ca.pem");
    std::fs::write(&ca_file, ca.ca_pem()).unwrap();
    Setup { dir, server, ca: ca_file }
}

/// argus-cli with the fake server and its CA (or, `trust: false`, the system's roots, which do not trust it).
fn cli(s: &Setup, trust: bool, args: &[&str]) -> (i32, Value) {
    let mut c = Command::new(BIN);
    c.env_remove("SSL_CERT_DIR").args(["--update-server", &s.server.base()]).args(args);
    if trust {
        c.env("SSL_CERT_FILE", &s.ca);
    } else {
        c.env_remove("SSL_CERT_FILE");
    }
    let out = c.output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let json = serde_json::from_str(text.trim()).unwrap_or_else(|e| panic!("not one JSON object ({e}): {text}"));
    (out.status.code().unwrap(), json)
}

#[test]
fn directory_and_fetch() {
    let s = setup();
    let (st, j) = cli(&s, true, &["updates", "directory"]);
    assert_eq!(st, 0, "{j}");
    assert_eq!(j["channels"][0]["id"], "release");
    assert_eq!(j["channels"][0]["latest"]["version"], "9.9.9");
    let out = s.dir.join("fw.dfu");
    let (st, j) = cli(&s, true, &["updates", "fetch", "release", "full_dfu", "f7", out.to_str().unwrap()]);
    assert_eq!(st, 0, "{j}");
    assert_eq!(std::fs::read(&out).unwrap(), flipper_fake::firmware::firmware());
    // never over an existing file
    let (st, j) = cli(&s, true, &["updates", "fetch", "release", "full_dfu", "f7", out.to_str().unwrap()]);
    assert_eq!((st, j["error"]["code"].as_str()), (1, Some("exists")));
    let (st, j) = cli(&s, true, &["updates", "fetch", "release", "full_dfu", "f18", s.dir.join("x").to_str().unwrap()]);
    assert_eq!((st, j["error"]["code"].as_str()), (1, Some("not_found")));
    assert!(!s.dir.join("x").exists());
}

/// The server names no country from now on.
fn no_country(s: &Setup) {
    std::fs::write(s.dir.join("fw/bundle"), region_bundle(None)).unwrap();
}

/// A region file's bytes for `country`, as the firmware reads them.
fn region_bytes(s: &Setup, country: &str) -> Vec<u8> {
    let out = s.dir.join(format!("want-{country}"));
    let (st, j) = cli(s, true, &["--country", country, "region", out.to_str().unwrap()]);
    assert_eq!((st, j["region_data"]["country"].as_str()), (0, Some(country)), "{j}");
    let data = std::fs::read(&out).unwrap();
    std::fs::remove_file(&out).unwrap();
    assert_eq!(&data[..4], [b"\x0a\x02", country.as_bytes()].concat(), "the country first");
    data
}

#[test]
fn region_file() {
    let s = setup();
    let out = s.dir.join("region_data");
    let (st, j) = cli(&s, true, &["region", out.to_str().unwrap()]);
    assert_eq!(st, 0, "{j}");
    assert_eq!((j["region_data"]["country"].as_str(), j["region_data"]["bands"].as_array().map(Vec::len)), (Some("DE"), Some(2)));
    let data = std::fs::read(&out).unwrap();
    assert_eq!((&data[..4], j["region_data"]["bytes"].as_u64()), (&b"\x0a\x02DE"[..], Some(data.len() as u64)));
    // no country from the server: --country, in either case
    no_country(&s);
    for cc in ["US", "us"] {
        let us = s.dir.join(cc);
        let (st, j) = cli(&s, true, &["--country", cc, "region", us.to_str().unwrap()]);
        assert_eq!(
            (st, j["region_data"]["country"].as_str(), j["region_data"]["bands"].as_array().map(Vec::len)),
            (0, Some("US"), Some(3))
        );
    }
    // and none at all: no file, and how to name one
    let none = s.dir.join("none");
    let (st, j) = cli(&s, true, &["region", none.to_str().unwrap()]);
    assert_eq!((st, j["error"]["code"].as_str()), (1, Some("no_country")), "{j}");
    assert!(j["error"]["message"].as_str().unwrap().contains("--country CC"), "{j}");
    assert!(!none.exists());
}

/// `--country` takes two characters, as the bundle's countries have, and nothing else.
#[test]
fn a_country_is_two_letters_or_digits() {
    let s = setup();
    let out = s.dir.join("r");
    for cc in ["", "D", "DEU", "GERMANY", "D-", "\u{e9}"] {
        let (st, j) = cli(&s, true, &["--country", cc, "region", out.to_str().unwrap()]);
        assert_eq!((st, j["error"]["code"].as_str()), (2, Some("usage")), "{cc:?}: {j}");
    }
    assert!(s.server.requests.lock().unwrap().is_empty(), "nothing was asked for");
    // one from the server that the firmware cannot hold (it keeps three characters) counts as none
    std::fs::write(s.dir.join("fw/bundle"), region_bundle(Some("GERMANY"))).unwrap();
    let (st, j) = cli(&s, true, &["region", out.to_str().unwrap()]);
    assert_eq!((st, j["error"]["code"].as_str()), (1, Some("no_country")), "{j}");
    assert!(!out.exists());
}

#[test]
fn untrusted_or_plain_servers_are_refused() {
    let s = setup();
    // the system's roots do not trust the test CA: the TLS handshake fails, nothing is written
    let out = s.dir.join("r");
    let (st, j) = cli(&s, false, &["region", out.to_str().unwrap()]);
    // (a system with no root certificates at all stops before connecting: "setup")
    assert!(st == 1 && matches!(j["error"]["code"].as_str(), Some("network" | "setup")), "{j}");
    assert!(!out.exists());
    let plain = s.server.base().replace("https://", "http://");
    let out = Command::new(BIN).args(["--update-server", &plain, "updates", "directory"]).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(s.server.requests.lock().unwrap().is_empty(), "nothing reached the server");
}

/// A fake Flipper on a Unix socket, session after session, until [`Device::finish`].
struct Device {
    sock: PathBuf,
    stop: Arc<AtomicBool>,
    server: JoinHandle<(FakeFlipper, Vec<String>)>,
}

impl Device {
    fn start(dir: &Path, fake: FakeFlipper) -> Device {
        Device::start_with(dir, fake, |_| {})
    }

    /// As [`Device::start`]; `ended` gets the fake after each session (what a new firmware makes of its storage).
    fn start_with(dir: &Path, fake: FakeFlipper, mut ended: impl FnMut(&FakeFlipper) + Send + 'static) -> Device {
        let sock = dir.join("f.sock");
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let server = std::thread::spawn(move || {
            let mut requests = Vec::new();
            while let Ok((mut c, _)) = listener.accept() {
                if flag.load(Ordering::SeqCst) {
                    break;
                }
                let t = fake.serve(&mut c).unwrap_or_default();
                requests.extend(t.requests.iter().map(flipper_fake::describe));
                ended(&fake);
            }
            (fake, requests)
        });
        Device { sock, stop, server }
    }

    /// The files on the fake (`FakeFlipper::dump`) and the requests it saw.
    fn finish(self) -> (String, Vec<String>) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.sock);
        let (fake, requests) = self.server.join().unwrap();
        (fake.dump(), requests)
    }
}

/// argus-cli on this fake: exit status, JSON, the files on the fake afterwards and the requests it saw.
fn on_device(s: &Setup, fake: FakeFlipper, args: &[&str]) -> (i32, Value, String, Vec<String>) {
    let device = Device::start(&s.dir, fake);
    let sock = device.sock.clone();
    let mut full = vec!["--socket", sock.to_str().unwrap(), "--timeout", "2000"];
    full.extend_from_slice(args);
    let (st, j) = cli(s, true, &full);
    let (dump, requests) = device.finish();
    (st, j, dump, requests)
}

/// The dump's line of `/int/.region_data`.
fn region_line(dump: &str) -> Option<&str> {
    dump.lines().find(|l| l.starts_with("f /int/.region_data "))
}

/// The dump's line of `/int/.region_data` with these bytes.
fn region_with(data: &[u8]) -> Option<String> {
    Some(format!("f /int/.region_data {} {}", data.len(), hex::encode(Md5::digest(data))))
}

fn region_writes(requests: &[String]) -> usize {
    requests.iter().filter(|r| r.contains("StorageWriteRequest /int/.region_data")).count()
}

/// The result of a step that wrote no region data because no country is known: how to name one is in it.
fn says_no_country(v: &Value) -> &str {
    assert_eq!((v["written"].as_bool(), v["error"]["code"].as_str()), (Some(false), Some("no_country")), "{v}");
    let m = v["error"]["message"].as_str().unwrap();
    assert!(m.contains("--country CC"), "{m}");
    m
}

/// `recovery finish` on a device of region 1 (not the development region): the bundle is fetched before the
/// device is touched, and its data lands in /int/.region_data after the resources, before the restart. A bundle
/// that cannot be fetched changes nothing on the device.
#[test]
fn finish_writes_region_data() {
    let s = setup();
    let bundle = s.dir.join("fw/flipper-z-any-resources-test.tgz");
    let args = ["recovery", "finish", bundle.to_str().unwrap(), "--yes"];
    let region1 = || FakeFlipper::standard().with_region(1);
    let (st, j, dump, _) = on_device(&s, region1(), &args);
    assert_eq!(st, 0, "{j}");
    assert_eq!(j["firmware"]["region"], 1);
    assert_eq!(
        (j["firmware"]["region_data"]["country"].as_str(), j["firmware"]["region_data"]["written"].as_bool()),
        (Some("DE"), Some(true))
    );
    assert_eq!(region_line(&dump), region_with(&region_bytes(&s, "DE")).as_deref(), "{dump}");
    // the server has no bundle: nothing on the device changes
    std::fs::remove_file(s.dir.join("fw/bundle")).unwrap();
    let (st, j, dump, _) = on_device(&s, region1(), &args);
    assert_eq!((st, j["error"]["code"].as_str()), (1, Some("network")), "{j}");
    assert_eq!(dump, region1().dump());
}

/// The server names no country and there is no --country: the job is done all the same, without region data, and the
/// result says what a Flipper of that region does then.
#[test]
fn finish_without_a_country_writes_no_region_data() {
    let s = setup();
    no_country(&s);
    let bundle = s.dir.join("fw/flipper-z-any-resources-test.tgz");
    let args = ["recovery", "finish", bundle.to_str().unwrap(), "--yes"];
    for (region, means) in [
        (1, "the bands built in for Europe and Russia"),
        (2, "the bands built in for the USA, Canada, and Australia"),
        (3, "the bands built in for Japan"),
        (4, "its Sub-GHz app won't open and it can't send on any frequency"),
    ] {
        let (st, j, dump, requests) = on_device(&s, FakeFlipper::standard().with_region(region), &args);
        assert_eq!(st, 0, "{j}");
        let m = says_no_country(&j["firmware"]["region_data"]);
        assert!(m.contains(means) && m.contains("push FILE /int/.region_data"), "{m}");
        assert_eq!((region_line(&dump), region_writes(&requests)), (None, 0), "{dump}");
        assert_eq!((j["firmware"]["assets"]["files_written"].as_u64(), j["firmware"]["restarted"].as_bool()), (Some(4), Some(true)), "{j}");
        assert!(requests.last().unwrap().contains("SystemRebootRequest"), "{requests:?}");
    }
    // the card's region data from before stays
    let (st, j, dump, _) = on_device(&s, FakeFlipper::standard().with_region(1).with_old_region_data(), &args);
    assert_eq!(st, 0, "{j}");
    assert_eq!(region_line(&dump), region_with(REGION_FILE).as_deref());
    // --country names one
    let (st, j, dump, _) = on_device(&s, FakeFlipper::standard().with_region(1), &[&["--country", "US"][..], &args[..]].concat());
    assert_eq!((st, j["firmware"]["region_data"]["country"].as_str()), (0, Some("US")), "{j}");
    assert_eq!(region_line(&dump), region_with(&region_bytes(&s, "US")).as_deref());
}

#[test]
fn an_update_without_a_country_keeps_the_region_data_the_flipper_has() {
    let s = setup();
    let package = s.dir.join("fw/flipper-z-f7-update-test.tgz");
    let args = ["update", package.to_str().unwrap(), "--yes"];
    let device = || FakeFlipper::standard().with_region(1).with_old_region_data();
    let armed = |requests: &[String]| requests.iter().any(|r| r.contains("SystemUpdateRequest /ext/update/f7-update-test/update.fuf"));
    // the server names one: the fresh data, as ever
    let (st, j, dump, requests) = on_device(&s, device(), &args);
    assert_eq!((st, j["region_data"]["country"].as_str(), j["region_data"]["written"].as_bool()), (0, Some("DE"), Some(true)), "{j}");
    assert!(armed(&requests), "{requests:?}");
    assert_eq!(region_line(&dump), region_with(&region_bytes(&s, "DE")).as_deref());
    no_country(&s);
    let (st, j, dump, requests) = on_device(&s, device(), &args);
    assert_eq!((st, j["ok"].as_bool()), (0, Some(true)), "{j}");
    assert!(says_no_country(&j["region_data"]).contains("keeps the region data it has"), "{j}");
    assert_eq!((region_line(&dump), region_writes(&requests)), (region_with(REGION_FILE).as_deref(), 0));
    assert!(armed(&requests), "{requests:?}");
    // one that has none gets none
    let (_, _, dump, _) = on_device(&s, FakeFlipper::standard().with_region(1), &args);
    assert_eq!(region_line(&dump), None);
    // --country names one
    let (st, j, dump, _) = on_device(&s, device(), &[&["--country", "US"][..], &args[..]].concat());
    assert_eq!((st, j["region_data"]["country"].as_str()), (0, Some("US")), "{j}");
    assert_eq!(region_line(&dump), region_with(&region_bytes(&s, "US")).as_deref());
}

/// argus-cli with a fake bootloader on `--dfu-socket` too, through the chip's resets.
fn through_the_bootloader(s: &Setup, device: Device, args: &[&str]) -> (i32, Value, FakeDfu, String, Vec<String>) {
    let sock = s.dir.join("dfu.sock");
    let stop = Arc::new(AtomicBool::new(false));
    let (path, flag) = (sock.clone(), stop.clone());
    let faults = Faults { fus_model: true, fus: Some([0xFF, 0xFE]), ..Faults::default() };
    let chip = std::thread::spawn(move || dfu::serve_with_resets(FakeDfu::new(faults), &path, Duration::from_millis(20), &flag));
    while !sock.exists() {
        std::thread::sleep(Duration::from_millis(2));
    }
    let port = device.sock.clone();
    let mut full = vec!["--socket", port.to_str().unwrap(), "--dfu-socket", sock.to_str().unwrap(), "--timeout", "2000", "--poll-ms", "10"];
    full.extend_from_slice(args);
    let (st, j) = cli(s, true, &full);
    stop.store(true, Ordering::SeqCst);
    let chip = chip.join().unwrap();
    let (dump, requests) = device.finish();
    (st, j, chip, dump, requests)
}

#[test]
fn a_repair_without_a_country_ends_without_region_data() {
    let s = setup();
    no_country(&s);
    let fw = |name: &str| s.dir.join("fw").join(name).to_str().unwrap().to_string();
    let (firmware, ob, radio, resources) = (fw("firmware.dfu"), fw("ob.data"), fw("radio.bin"), fw("flipper-z-any-resources-test.tgz"));
    let args = ["recovery", "repair", &firmware, &ob, &radio, "--resources", &resources, "--yes"];
    let device = Device::start(&s.dir, FakeFlipper::standard().with_region(4));
    let (st, j, chip, dump, requests) = through_the_bootloader(&s, device, &args);
    assert_eq!((st, j["ok"].as_bool()), (0, Some(true)), "{j}");
    assert!(chip.booted_firmware);
    assert!(says_no_country(&j["firmware"]["region_data"]).contains("its Sub-GHz app won't open"), "{j}");
    assert_eq!((region_line(&dump), region_writes(&requests)), (None, 0));
    assert!(dump.contains("f /ext/Readme.txt "), "{dump}");
    // from the server's files, the same
    let device = Device::start(&s.dir, FakeFlipper::standard().with_region(1));
    let (st, j, _, dump, _) = through_the_bootloader(&s, device, &["recovery", "repair-from-server", "release", "--yes"]);
    assert_eq!(st, 0, "{j}");
    says_no_country(&j["firmware"]["region_data"]);
    assert_eq!(region_line(&dump), None);
    // and with a country as ever
    std::fs::write(s.dir.join("fw/bundle"), region_bundle(Some("DE"))).unwrap();
    let device = Device::start(&s.dir, FakeFlipper::standard().with_region(1));
    let (st, j, _, dump, _) = through_the_bootloader(&s, device, &args);
    assert_eq!((st, j["firmware"]["region_data"]["country"].as_str()), (0, Some("DE")), "{j}");
    assert_eq!(region_line(&dump), region_with(&region_bytes(&s, "DE")).as_deref());
}

/// The old update path: `/int` backed up, the firmware through the bootloader, `/int` restored. The fake's `/int` is
/// empty after the first session, as a new firmware that does not see the old one's internal storage finds it.
#[test]
fn a_legacy_update_without_a_country_brings_back_only_a_good_region_file() {
    let s = setup();
    let fw = |name: &str| s.dir.join("fw").join(name).to_str().unwrap().to_string();
    let (firmware, ob, resources) = (fw("firmware.dfu"), fw("ob.data"), fw("flipper-z-any-resources-test.tgz"));
    let run = |fake: FakeFlipper, n: usize| {
        let backup = s.dir.join(format!("int-{n}.tgz"));
        let mut sessions = 0;
        let device = Device::start_with(&s.dir, fake, move |f| {
            sessions += 1;
            if sessions == 1 {
                f.with_storage(|st| st.factory_reset());
            }
        });
        let args = ["recovery", "legacy-update", &firmware, &ob, "--resources", &resources, "--backup", backup.to_str().unwrap(), "--yes"];
        let (st, j, chip, dump, requests) = through_the_bootloader(&s, device, &args);
        assert_eq!((st, j["ok"].as_bool()), (0, Some(true)), "{j}");
        assert!(chip.booted_firmware);
        assert!(dump.contains("f /int/sub/deep.txt "), "/int is back: {dump}");
        (j, dump, region_writes(&requests))
    };
    let region1 = || FakeFlipper::standard().with_region(1);
    // the server names a country: the fresh data, over the backup's
    let (j, dump, writes) = run(region1().with_old_region_data(), 1);
    assert_eq!((j["firmware"]["region_data"]["country"].as_str(), writes), (Some("DE"), 2), "{j}");
    assert_eq!(region_line(&dump), region_with(&region_bytes(&s, "DE")).as_deref());
    no_country(&s);
    // none: the backup's good file is what the Flipper has
    let (j, dump, writes) = run(region1().with_old_region_data(), 2);
    assert!(says_no_country(&j["firmware"]["region_data"]).contains("has the region data from the backup"), "{j}");
    assert_eq!((region_line(&dump), writes), (region_with(REGION_FILE).as_deref(), 1));
    // the backup's has no country: it stays out and is named
    let (j, dump, writes) = run(region1().with_region_file(REGION_FILE_WITHOUT_COUNTRY), 3);
    assert_eq!((region_line(&dump), writes), (None, 0), "{j}");
    assert_eq!(j["firmware"]["restored"]["left_out"][0]["path"], "/int/.region_data", "{j}");
    assert!(says_no_country(&j["firmware"]["region_data"]).contains("the bands built in for Europe and Russia"), "{j}");
    // the backup has none
    let (j, dump, _) = run(region1(), 4);
    assert_eq!((region_line(&dump), j["firmware"]["restored"]["left_out"].as_array().map(Vec::len)), (None, Some(0)), "{j}");
}

/// A backup of the fake's `/int` with this region file.
fn backup_with(s: &Setup, region_file: &[u8]) -> PathBuf {
    let mut int = standard_int();
    int.push(Raw::file("int/.region_data", region_file));
    let file = s.dir.join("backup.tgz");
    std::fs::write(&file, gzip(&tar(&int, true))).unwrap();
    file
}

#[test]
fn restore_leaves_out_a_region_file_without_a_country() {
    let s = setup();
    let file = backup_with(&s, REGION_FILE_WITHOUT_COUNTRY);
    // without --yes: named already
    let (st, j) = cli(&s, true, &["--socket", "/nonexistent", "restore", file.to_str().unwrap()]);
    assert_eq!((st, j["files"].as_u64(), j["left_out"][0]["path"].as_str()), (2, Some(4), Some("/int/.region_data")), "{j}");
    let args = ["restore", file.to_str().unwrap(), "--yes"];
    let (st, j, dump, requests) = on_device(&s, FakeFlipper::standard().with_changed_int(), &args);
    assert_eq!((st, j["files"].as_u64(), j["left_out"][0]["path"].as_str()), (0, Some(4), Some("/int/.region_data")), "{j}");
    assert!(j["left_out"][0]["reason"].as_str().unwrap().contains("no country"), "{j}");
    assert_eq!((region_line(&dump), region_writes(&requests)), (None, 0), "{dump}");
    assert!(dump.contains("f /int/sub/deep.txt "), "the rest is back: {dump}");
    // the Flipper's own stays
    let (_, _, dump, _) = on_device(&s, FakeFlipper::standard().with_old_region_data(), &args);
    assert_eq!(region_line(&dump), region_with(REGION_FILE).as_deref());
    // a good one comes back byte for byte, also one with a longer country, which the firmware cuts to three characters
    for good in [REGION_FILE, b"\x0a\x07GERMANY\x12\x04\x08\x01\x10\x02"] {
        backup_with(&s, good);
        let (st, j, dump, _) = on_device(&s, FakeFlipper::standard(), &args);
        assert_eq!((st, j["files"].as_u64(), j["left_out"].as_array().map(Vec::len)), (0, Some(5), Some(0)), "{j}");
        assert_eq!(region_line(&dump), region_with(good).as_deref());
    }
}

#[test]
fn push_refuses_a_region_file_without_a_country() {
    let s = setup();
    let file = s.dir.join("r");
    std::fs::write(&file, REGION_FILE_WITHOUT_COUNTRY).unwrap();
    // /int is the card's .int folder, and the card takes a name in any case
    for path in ["/int/.region_data", "/ext/.int/.region_data", "/any/.int/.Region_Data"] {
        let (st, j, dump, requests) = on_device(&s, FakeFlipper::standard(), &["push", file.to_str().unwrap(), path, "--yes"]);
        assert_eq!((st, j["error"]["code"].as_str()), (1, Some("invalid")), "{path}: {j}");
        assert!(j["error"]["message"].as_str().unwrap().contains("no country"), "{j}");
        assert_eq!((dump, requests), (FakeFlipper::standard().dump(), Vec::new()), "{path}: nothing was sent");
    }
    // elsewhere it is a file like any other, and a good region file goes where it belongs
    let (st, j, _, _) = on_device(&s, FakeFlipper::standard(), &["push", file.to_str().unwrap(), "/ext/r", "--yes"]);
    assert_eq!(st, 0, "{j}");
    std::fs::write(&file, REGION_FILE).unwrap();
    let (st, j, dump, _) = on_device(&s, FakeFlipper::standard(), &["push", file.to_str().unwrap(), "/int/.region_data", "--yes"]);
    assert_eq!((st, region_line(&dump)), (0, region_with(REGION_FILE).as_deref()), "{j}");
}
