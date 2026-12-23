//! Phase-4 writes against the fake Flipper: the firmware's rules for write, mkdir, remove and
//! rename, writes with status pings, reboot and factory reset, and restores (the archive
//! checks with every hostile archive, a conflict refused before writing, a restore that brings
//! /int back).

use std::os::unix::net::UnixStream;
use std::thread;
use std::time::Duration;

use flipper_fake::{archives, firmware, FakeFlipper, Transcript, REGION_FILE, REGION_FILE_WITHOUT_COUNTRY};
use flipper_rpc::assets::{read_bundle, BundleLimits};
use flipper_rpc::proto::pb::main::Content;
use flipper_rpc::proto::pb::CommandStatus;
use flipper_rpc::restore::{read_backup, ArchiveLimits};
use flipper_rpc::write::RebootMode;
use flipper_rpc::{RpcError, Session};

const TIMEOUT: Duration = Duration::from_millis(2000);

/// Runs `client` against `fake`; returns its result, what was sent, and the storage afterwards.
fn run<R: Send + 'static>(fake: FakeFlipper, client: impl FnOnce(Session<UnixStream>) -> R + Send + 'static) -> (R, Transcript, String) {
    let (a, mut b) = UnixStream::pair().unwrap();
    let server = thread::spawn(move || {
        let t = fake.serve(&mut b).unwrap_or_default();
        (t, fake.dump())
    });
    let r = client(Session::start(a, TIMEOUT).unwrap());
    let (t, dump) = server.join().unwrap();
    (r, t, dump)
}

fn device_err(r: Result<(), RpcError>) -> CommandStatus {
    match r {
        Err(RpcError::Device(s)) => s,
        other => panic!("expected a device error, got {other:?}"),
    }
}

fn line<'a>(dump: &'a str, path: &str) -> Option<&'a str> {
    dump.lines().find(|l| l.split(' ').nth(1) == Some(path))
}

#[test]
fn firmware_rules_for_mkdir_remove_rename() {
    let ((), _, dump) = run(FakeFlipper::standard(), |mut s| {
        use CommandStatus::*;
        assert_eq!(device_err(s.storage_mkdir("/int")), ErrorStorageExist, "/int always exists (alias of /ext/.int)");
        assert_eq!(device_err(s.storage_mkdir("/int/sub")), ErrorStorageExist);
        assert_eq!(device_err(s.storage_mkdir("/int/no/such")), ErrorStorageNotExist);
        assert_eq!(device_err(s.storage_mkdir("/elsewhere")), ErrorStorageInvalidName);
        s.storage_mkdir("/int/new").unwrap();
        assert_eq!(device_err(s.storage_remove("/int", false)), ErrorStorageDirNotEmpty);
        assert_eq!(device_err(s.storage_remove("/int/sub", false)), ErrorStorageDirNotEmpty);
        s.storage_remove("/int/missing.txt", false).unwrap();
        s.storage_remove("/int/empty.txt", false).unwrap();
        s.storage_remove("/int/new", false).unwrap();
        s.storage_rename("/int/favorites.txt", "/int/renamed.txt").unwrap();
        assert_eq!(device_err(s.storage_rename("/int/favorites.txt", "/int/x")), ErrorStorageNotExist);
        assert_eq!(device_err(s.storage_rename("/int/renamed.txt", "/int/.bt.settings")), ErrorStorageExist);
        s.storage_rename("/int/sub", "/int/moved").unwrap();
        s.storage_remove("/int/moved", true).unwrap();
        // refused before anything is sent
        assert!(matches!(s.storage_mkdir("/int/caf\u{e9}"), Err(RpcError::Invalid(_))));
        assert!(matches!(s.storage_rename("/int/a", "/int/../b"), Err(RpcError::Invalid(_))));
        // the session is still usable after all those errors
        assert_eq!(s.protobuf_version().unwrap(), (0, 25));
    });
    assert!(line(&dump, "/int/empty.txt").is_none());
    assert!(line(&dump, "/int/renamed.txt").is_some_and(|l| l.contains(" 37 ")));
    assert!(line(&dump, "/int/favorites.txt").is_none());
    assert!(!dump.contains("/int/sub") && !dump.contains("/int/moved"));
    assert!(line(&dump, "/int").is_some());
}

#[test]
fn writes_replace_files_and_ping_like_the_cpp_app() {
    let big: Vec<u8> = (0..300 * 1024).map(|i| (i % 253) as u8).collect();
    let big2 = big.clone();
    let ((), t, dump) = run(FakeFlipper::standard(), move |mut s| {
        s.storage_write("/int/favorites.txt", b"new").unwrap();
        s.storage_write("/int/zero.txt", b"").unwrap();
        s.storage_write("/ext/big.bin", &big2).unwrap();
        assert_eq!(device_err(s.storage_write("/int/no/such.txt", b"x")), CommandStatus::ErrorStorageNotExist);
        assert_eq!(device_err(s.storage_write("/int/sub", b"x")), CommandStatus::ErrorStorageDenied);
        let mut back = Vec::new();
        s.storage_read("/ext/big.bin", &mut back, 1 << 20).unwrap();
        assert_eq!(back, big2);
    });
    assert!(line(&dump, "/int/favorites.txt").unwrap().contains(" 3 "));
    assert!(line(&dump, "/int/zero.txt").unwrap().contains(" 0 "));
    assert!(line(&dump, "/ext/big.bin").unwrap().contains(&format!(" {} ", big.len())));
    let pings = t.requests.iter().filter(|m| matches!(m.content, Some(Content::SystemPingRequest(_)))).count();
    assert_eq!(pings, 99, "a ping every 3 chunks of 300, none after the last");
    let empty =
        t.requests.iter().find(|m| matches!(&m.content, Some(Content::StorageWriteRequest(w)) if w.path == "/int/zero.txt")).unwrap();
    assert!(matches!(&empty.content, Some(Content::StorageWriteRequest(w)) if w.file.is_none()), "an empty file is sent without a file");
}

#[test]
fn another_request_interrupts_a_write_as_the_firmware_does() {
    // Frames of an unfinished write, then a list: the firmware answers the write's id with
    // "continuous command interrupted" and keeps what was written.
    let ((), t, dump) = run(FakeFlipper::standard(), |mut s| {
        let id = s.new_id().unwrap();
        let frames = flipper_rpc::write::write_frames("/int/part.bin", &[9u8; 2048]);
        let first = frames.into_iter().next().flatten().unwrap();
        s.send_frames(id, vec![first]).unwrap();
        // the list after it; the interrupted write's answer comes first
        s.storage_list("/int").unwrap();
    });
    assert!(line(&dump, "/int/part.bin").unwrap().contains(" 1024 "));
    assert_eq!(t.requests.len(), 2);
}

#[test]
fn reboot_and_factory_reset_end_the_session() {
    let (gone, t, dump) = run(FakeFlipper::standard(), |mut s| {
        s.factory_reset().unwrap();
        s.wait_until_gone(Duration::from_secs(5))
    });
    assert!(gone);
    assert!(matches!(t.requests.last().unwrap().content, Some(Content::SystemFactoryResetRequest(_))));
    assert!(!dump.lines().any(|l| l.split(' ').nth(1).is_some_and(|p| p.starts_with("/int/"))), "/int is formatted");
    let (gone, t, dump2) = run(FakeFlipper::standard(), |mut s| {
        s.system_reboot(RebootMode::Os).unwrap();
        s.wait_until_gone(Duration::from_secs(5))
    });
    assert!(gone && t.requests.len() == 1);
    assert_eq!(dump2, FakeFlipper::standard().dump(), "a reboot changes nothing");
}

#[test]
fn every_hostile_archive_is_refused_and_the_good_ones_read() {
    for (name, why, bytes) in archives::hostile() {
        let r = read_backup(&bytes[..], &ArchiveLimits::default());
        assert!(r.is_err(), "{name} ({why}) was accepted");
    }
    let bomb = archives::bomb();
    assert!(bomb.len() < 1 << 20, "the bomb is small: {}", bomb.len());
    assert!(read_backup(&bomb[..], &ArchiveLimits::default()).unwrap_err().0.contains("decompressed"));
    for (name, bytes) in archives::good() {
        let a = read_backup(&bytes[..], &ArchiveLimits::default()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let paths: Vec<&str> = a.entries.iter().map(|e| e.path.as_str()).collect();
        // breadth first, each folder's names in byte order
        let mut want = vec!["/int/.bt.settings", "/int/empty.txt", "/int/favorites.txt"];
        if name == "large-file" {
            want.push("/int/large.bin");
        }
        want.extend(["/int/sub", "/int/sub/deep.txt", "/int/sub/inner"]);
        assert_eq!(paths, want, "{name}");
    }
}

#[test]
fn restore_brings_int_back_and_refuses_a_conflict_before_writing() {
    let archive = read_backup(&archives::gzip(&archives::tar(&archives::standard_int(), true))[..], &ArchiveLimits::default()).unwrap();
    let a2 = archive.clone();
    let (r, _, dump) = run(FakeFlipper::standard().with_changed_int(), move |mut s| s.restore(&a2));
    let r = r.unwrap();
    assert_eq!((r.dirs_made, r.dirs_kept, r.files), (0, 2, 4));
    let expected: Vec<String> = FakeFlipper::standard().dump().lines().map(str::to_string).collect();
    let got: Vec<String> = dump.lines().filter(|l| !l.starts_with("f /int/extra.txt ")).map(str::to_string).collect();
    assert_eq!(got, expected);
    assert!(line(&dump, "/int/extra.txt").is_some(), "files not in the backup stay");

    // /int/sub is a file on the device: nothing is written at all
    let start = FakeFlipper::standard().with_int_conflict().dump();
    let (r, t, dump) = run(FakeFlipper::standard().with_int_conflict(), move |mut s| s.restore(&archive));
    assert!(matches!(r, Err(RpcError::Invalid(ref m)) if m.contains("/int/sub")), "{r:?}");
    assert_eq!(dump, start);
    assert!(t.requests.iter().all(|m| matches!(m.content, Some(Content::StorageListRequest(_)))));

    // a restore into an empty /int makes the folders
    let archive = read_backup(&archives::gzip(&archives::tar(&archives::standard_int(), true))[..], &ArchiveLimits::default()).unwrap();
    let mut empty = FakeFlipper::standard();
    empty.nodes.retain(|n| !n.path.starts_with("/int/"));
    let (r, _, dump) = run(empty, move |mut s| s.restore(&archive));
    assert_eq!(r.unwrap().dirs_made, 2);
    assert_eq!(dump, FakeFlipper::standard().dump());
}

/// The firmware crashes at every start on a region file without a country: no write sends one, whatever the path calls
/// that file (`/int` is the card's `.int` folder; FatFs takes a name in any case, with separators doubled and trailing
/// dots and spaces, and ends it at a control character), nor one that cannot be read or whose country the firmware could
/// not hold. Nor does a file without one get there by a rename.
#[test]
fn a_region_file_without_a_country_is_never_sent() {
    let ((), t, dump) = run(FakeFlipper::standard(), |mut s| {
        let paths = [
            "/int/.region_data",
            "/int/.REGION_DATA",
            "/int//.region_data",
            "/int/.region_data. ",
            "/ext/.int/.region_data",
            "/any/.int/.region_data",
            "/int/.region_data\n/x",
        ];
        for path in paths {
            for data in [REGION_FILE_WITHOUT_COUNTRY, &REGION_FILE[..8], b"\x0a\x00", b"text", b"", b"\x0a\x01\x00", b"\x0a\x02\xff\xfe"] {
                let r = s.storage_write(path, data);
                assert!(matches!(&r, Err(RpcError::Invalid(m)) if m.contains("no country")), "{path:?} {data:02x?}: {r:?}");
            }
        }
        s.storage_write("/int/.region_data", REGION_FILE).unwrap();
        // any other file may hold what it likes
        s.storage_write("/int/.region_data.bak", REGION_FILE_WITHOUT_COUNTRY).unwrap();
        s.storage_write("/int/good", REGION_FILE).unwrap();
        s.storage_remove("/int/.region_data", false).unwrap();
        let r = s.storage_rename("/int/.region_data.bak", "/int/.Region_Data");
        assert!(matches!(&r, Err(RpcError::Invalid(m)) if m.contains("no country")), "{r:?}");
        s.storage_rename("/int/good", "/int/.region_data").unwrap();
    });
    let writes = t.requests.iter().filter(|r| matches!(r.content, Some(Content::StorageWriteRequest(_)))).count();
    let renames = t.requests.iter().filter(|r| matches!(r.content, Some(Content::StorageRenameRequest(_)))).count();
    assert_eq!((writes, renames), (3, 1), "only the good ones went out: {:?}", t.requests);
    assert!(line(&dump, "/int/.region_data").is_some_and(|l| l.contains(&format!(" {} ", REGION_FILE.len()))));
}

#[test]
fn a_backup_gives_back_only_a_region_file_with_a_country() {
    let read = |name: &str, data: &[u8]| {
        let mut int = archives::standard_int();
        int.push(archives::Raw::file(name, data));
        read_backup(&archives::gzip(&archives::tar(&int, true))[..], &ArchiveLimits::default()).unwrap()
    };
    for name in ["int/.region_data", "int/.Region_Data"] {
        let bad = read(name, REGION_FILE_WITHOUT_COUNTRY);
        assert_eq!((bad.files(), bad.left_out.as_slice(), bad.has_region_data()), (4, &[format!("/{name}")][..], false));
        let good = read(name, REGION_FILE);
        assert_eq!((good.files(), good.left_out.len(), good.has_region_data()), (5, 0, true), "{name}");
        assert!(good.entries.iter().any(|e| e.path == format!("/{name}") && e.data == REGION_FILE));
    }
    // a file of that name elsewhere is not the region file
    let other = read("int/sub/.region_data", REGION_FILE_WITHOUT_COUNTRY);
    assert_eq!((other.files(), other.left_out.len(), other.has_region_data()), (5, 0, false));
}

#[test]
fn an_install_goes_on_without_region_data_and_refuses_one_without_a_country_first() {
    let bundle = read_bundle(&firmware::resources_archive(false)[..], &BundleLimits::default()).unwrap();
    let b2 = bundle.clone();
    let (r, t, dump) = run(FakeFlipper::standard().with_region(1), move |mut s| s.finish_install(&b2, None, None));
    assert_eq!(r.unwrap().0.files_written, 4);
    assert!(line(&dump, "/int/.region_data").is_none());
    assert!(matches!(t.requests.last().unwrap().content, Some(Content::SystemRebootRequest(_))));
    let (r, t, _) =
        run(FakeFlipper::standard().with_region(1), move |mut s| s.finish_install(&bundle, Some(REGION_FILE_WITHOUT_COUNTRY), None));
    assert!(matches!(&r, Err(RpcError::Invalid(m)) if m.contains("no country")), "{r:?}");
    assert!(t.requests.is_empty(), "refused before anything is sent");
}

#[test]
fn update_uploads_the_package_arms_the_updater_and_skips_unchanged_files() {
    use flipper_rpc::update::{read_update_package, PackageLimits};
    let pkg = read_update_package(&archives::update_package(true)[..], &PackageLimits::default()).unwrap();
    assert_eq!(pkg.dir, "f7-update-test");
    let names: Vec<&str> = pkg.files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["firmware.dfu", "radio.bin", "resources.tar", "update.fuf", "updater.bin"]);
    let fake = FakeFlipper::standard();
    let p2 = pkg.clone();
    let (r, t, dump) = run(fake, move |mut s| s.update(&p2));
    let r = r.unwrap();
    assert_eq!((r.dirs_made, r.files_sent, r.files_kept), (2, 5, 0));
    assert!(matches!(&t.requests.last().unwrap().content, Some(Content::SystemRebootRequest(m)) if m.mode == 2));
    assert_eq!(dump.lines().filter(|l| l.starts_with("f /ext/update/f7-update-test/")).count(), 5);

    // the same package again on the same storage: MD5s, no writes
    let fake = FakeFlipper::standard();
    fake.with_storage(|s| {
        s.nodes.push(flipper_fake::Node { path: "/ext/update".into(), dir: true, size: 0 });
        s.nodes.push(flipper_fake::Node { path: "/ext/update/f7-update-test".into(), dir: true, size: 0 });
        for (name, data) in &pkg.files {
            let path = format!("/ext/update/f7-update-test/{name}");
            s.nodes.push(flipper_fake::Node { path: path.clone(), dir: false, size: data.len() as u32 });
            s.contents.insert(path, data.clone());
        }
    });
    let (r, t, _) = run(fake, move |mut s| s.update(&pkg));
    assert_eq!(r.unwrap().files_kept, 5);
    assert!(!t.requests.iter().any(|m| matches!(m.content, Some(Content::StorageWriteRequest(_)))));

    // a manifest the updater refuses: no reboot
    let bad = read_update_package(&archives::update_package(false)[..], &PackageLimits::default()).unwrap();
    let (r, t, _) = run(FakeFlipper::standard(), move |mut s| s.update(&bad));
    assert!(matches!(r, Err(RpcError::Invalid(ref m)) if m.contains("manifest invalid (3)")), "{r:?}");
    assert!(!t.requests.iter().any(|m| matches!(m.content, Some(Content::SystemRebootRequest(_)))));
}

#[test]
fn update_packages_must_be_one_folder_of_plain_files() {
    use archives::{gzip, tar, Raw};
    use flipper_rpc::update::{read_update_package, PackageLimits};
    let fuf = Raw::file("u/update.fuf", b"Filetype: Flipper firmware upgrade configuration\n");
    for (why, entries) in [
        ("no folder first", vec![Raw::file("update.fuf", b"x")]),
        ("no manifest", vec![Raw::dir("u/"), Raw::file("u/a.bin", b"x")]),
        ("a subfolder", vec![Raw::dir("u/"), fuf.clone(), Raw::dir("u/sub/")]),
        ("a second folder", vec![Raw::dir("u/"), fuf.clone(), Raw::dir("v/")]),
        ("a hidden file", vec![Raw::dir("u/"), fuf.clone(), Raw::file("u/.x", b"x")]),
        ("a name with ..", vec![Raw::dir("u/"), fuf.clone(), Raw::file("u/../x", b"x")]),
    ] {
        assert!(read_update_package(&gzip(&tar(&entries, true))[..], &PackageLimits::default()).is_err(), "{why}");
    }
    assert!(read_update_package(&gzip(&tar(&[Raw::dir("u/"), fuf], true))[..], &PackageLimits::default()).is_ok());
}
