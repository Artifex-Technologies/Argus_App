//! The scan line over the card's grid: it sweeps while the window is in front, at its own low rate; in a window behind,
//! a minimized one, under the console and with reduced motion it is not there and no frame is asked for.

mod common;

use std::time::Duration;

use argus_app::app::SCAN_FPS;
use common::*;
use flipper_fake::FakeFlipper;

fn connected(name: &str, motion: bool) -> (Harness, Fake) {
    let dir = tempdir(name);
    let fake = Fake::start(&dir, FakeFlipper { screen_frames: 1, ..FakeFlipper::standard() });
    let mut h = Harness::new(&dir, vec![socket_device(&fake.sock)], Options { motion, ..Options::default() });
    h.focused = false;
    h.wait("the device and its screen", |h| h.has("Open the screen"));
    h.settle();
    (h, fake)
}

/// Draws only when egui asks for it, as eframe does on a 60 Hz screen, and counts the frames of `seconds`.
fn frames(h: &mut Harness, seconds: f64) -> u32 {
    let (end, mut n) = (h.time + seconds, 0);
    while h.time < end {
        h.step();
        n += 1;
        // `step` has moved the clock on by one frame of the screen
        h.time += (h.repaint.as_secs_f64() - 1.0 / 60.0).clamp(0.0, seconds);
    }
    n
}

#[test]
fn it_sweeps_at_its_own_rate_while_the_window_is_in_front() {
    let (mut h, _fake) = connected("scan-front", true);
    let still = h.render();
    h.focused = true;
    let n = frames(&mut h, 20.0);
    println!("{} frames a second", f64::from(n) / 20.0);
    assert!((n as f64 / 20.0 - SCAN_FPS).abs() < 1.0, "{n} frames in 20 s");

    // a sweep from the top: half way down after two seconds
    h.focused = false;
    h.step();
    h.focused = true;
    h.step();
    h.time += 2.0;
    h.step();
    assert!(h.render() != still);
    h.snapshot("scan-line");
    let before = h.render();
    h.time += 1.0 / SCAN_FPS;
    h.step();
    assert!(h.render() != before, "it moved on");
}

#[test]
fn a_window_that_is_not_seen_in_front_does_no_work() {
    let (mut h, _fake) = connected("scan-behind", true);
    let still = h.render();
    let quiet = |h: &mut Harness, why: &str| {
        h.settle();
        assert_eq!(h.repaint, Duration::MAX, "{why}: no frame is asked for");
    };
    quiet(&mut h, "behind");
    h.focused = true;
    h.settle();
    assert!(h.repaint < Duration::from_millis(100) && h.render() != still, "in front it moves");
    h.focused = false;
    quiet(&mut h, "behind again");
    assert!(h.render() == still, "the line is gone");

    (h.focused, h.minimized) = (true, true);
    quiet(&mut h, "minimized");
    h.minimized = false;
    h.click("CONSOLE");
    quiet(&mut h, "under the console");
}

#[test]
fn reduced_motion_keeps_it_still() {
    let (mut h, _fake) = connected("scan-reduced", false);
    let still = h.render();
    h.focused = true;
    h.settle();
    assert_eq!(h.repaint, Duration::MAX, "no frame is asked for");
    assert!(h.render() == still);

    // the desktop's setting is followed while the app runs
    let set = |h: &Harness, v: &str| std::fs::write(h.dir.join("config/panel.conf"), format!("reduce_motion = {v}\n")).unwrap();
    set(&h, "no");
    h.time += 1.0;
    h.step();
    assert!(h.repaint < Duration::from_millis(100));
    set(&h, "yes");
    h.time += 1.0;
    h.settle();
    assert_eq!(h.repaint, Duration::MAX);
}
