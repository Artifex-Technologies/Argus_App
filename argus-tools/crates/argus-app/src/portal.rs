//! The desktop's own file chooser through the FileChooser portal (`org.freedesktop.portal.Desktop`; on Yggdrasil it is
//! Minos). Linux only: elsewhere, and where no portal answers, the app's own picker (`app/picker.rs`) is used. Everything
//! on the bus happens on a thread of the question's own; the window is woken when there is an answer.

// only Linux has a bus to talk to
#![cfg_attr(not(target_os = "linux"), allow(dead_code))]

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

use crate::device::Waker;

#[derive(Clone, Debug)]
pub enum Bus {
    Session,
    /// The bus at this address (the tests' own).
    Address(String),
}

pub struct Question {
    pub title: &'static str,
    /// Where to save a new file, not which file to open.
    pub save: bool,
    /// The folder to start in; the desktop's choice without one.
    pub folder: Option<PathBuf>,
    /// The name a new file is offered under.
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Picked(PathBuf),
    Canceled,
    /// Something was chosen that is no file on this computer.
    Elsewhere,
    /// No portal answered, or it went away: the app's own picker has to do.
    NoPortal,
}

/// How to take the question back.
enum Closer {
    Starting,
    Open(Box<dyn FnOnce() + Send>),
    /// Answered or taken back.
    Over,
}

/// A chooser that was asked for; dropping it closes the chooser.
pub struct Ask {
    rx: Receiver<Answer>,
    closer: Arc<Mutex<Closer>>,
}

impl Ask {
    pub fn start(bus: Bus, question: Question, waker: Option<Waker>) -> Ask {
        let (tx, rx) = mpsc::channel();
        let closer = Arc::new(Mutex::new(Closer::Starting));
        let c = closer.clone();
        std::thread::spawn(move || {
            let answer = ask(&bus, &question, &c);
            *lock(&c) = Closer::Over;
            let _ = tx.send(answer);
            if let Some(wake) = waker {
                wake();
            }
        });
        Ask { rx, closer }
    }

    /// The answer, once there is one.
    pub fn answer(&self) -> Option<Answer> {
        match self.rx.try_recv() {
            Ok(a) => Some(a),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Answer::NoPortal),
        }
    }
}

impl Drop for Ask {
    fn drop(&mut self) {
        if let Closer::Open(close) = std::mem::replace(&mut *lock(&self.closer), Closer::Over) {
            std::thread::spawn(close);
        }
    }
}

fn lock(c: &Mutex<Closer>) -> std::sync::MutexGuard<'_, Closer> {
    c.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(not(target_os = "linux"))]
fn ask(_: &Bus, _: &Question, _: &Mutex<Closer>) -> Answer {
    Answer::NoPortal
}

#[cfg(target_os = "linux")]
use linux::ask;

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::HashMap;
    use std::ffi::OsString;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use zbus::blocking::{connection::Builder, fdo::DBusProxy, MessageIterator};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
    use zbus::{message::Type, MatchRule};

    use super::{lock, Answer, Bus, Closer, Question};

    const PORTAL: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const REQUEST: &str = "org.freedesktop.portal.Request";
    const DBUS: &str = "org.freedesktop.DBus";

    /// How long the portal may take to take the question (it may have to be started first); the person may take any time.
    const TIMEOUT: Duration = Duration::from_secs(10);

    pub(super) fn ask(bus: &Bus, q: &Question, closer: &Mutex<Closer>) -> Answer {
        try_ask(bus, q, closer).unwrap_or(Answer::NoPortal)
    }

    fn try_ask(bus: &Bus, q: &Question, closer: &Mutex<Closer>) -> zbus::Result<Answer> {
        let builder = match bus {
            Bus::Session => Builder::session()?,
            Bus::Address(a) => Builder::address(a.as_str())?,
        };
        let conn = builder.method_timeout(TIMEOUT).build()?;

        // the answer is a signal on an object whose path is known before the question is asked, so none is missed
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let token = format!("argus_{}_{}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
        let me = conn.unique_name().map(|n| n.trim_start_matches(':').replace('.', "_")).unwrap_or_default();
        let handle = format!("{PATH}/request/{me}/{token}");
        let signal =
            |from, interface, member| MatchRule::builder().msg_type(Type::Signal).sender(from)?.interface(interface)?.member(member);
        let dbus = DBusProxy::new(&conn)?;
        dbus.add_match_rule(signal(PORTAL, REQUEST, "Response")?.build())?;
        dbus.add_match_rule(signal(DBUS, DBUS, "NameOwnerChanged")?.arg(0, PORTAL)?.build())?;
        let messages = MessageIterator::from(&conn);

        {
            let mut c = lock(closer);
            if matches!(*c, Closer::Over) {
                return Ok(Answer::Canceled);
            }
            let (conn, handle) = (conn.clone(), handle.clone());
            *c = Closer::Open(Box::new(move || {
                let _ = conn.call_method(Some(PORTAL), handle, Some(REQUEST), "Close", &());
                // ends the thread that waits for the answer
                let _ = conn.close();
            }));
        }

        let mut options: HashMap<&str, Value> = HashMap::from([("handle_token", Value::from(token))]);
        if let Some(f) = &q.folder {
            // a byte string ending in NUL, as the portal takes a folder
            options.insert("current_folder", Value::from([f.as_os_str().as_bytes(), b"\0"].concat()));
        }
        if q.save && !q.name.is_empty() {
            options.insert("current_name", Value::from(q.name.as_str()));
        }
        let method = if q.save { "SaveFile" } else { "OpenFile" };
        let reply = conn.call_method(Some(PORTAL), PATH, Some("org.freedesktop.portal.FileChooser"), method, &("", q.title, options))?;
        // an old portal (before 0.9) chooses the path itself
        let given: OwnedObjectPath = reply.body().deserialize()?;
        let portal = reply.header().sender().map(|s| s.to_string());

        for message in messages {
            let message = message?;
            let header = message.header();
            let sender = header.sender().map(|s| s.as_str());
            match (header.interface().map(|i| i.as_str()), header.member().map(|m| m.as_str())) {
                (Some(REQUEST), Some("Response")) if sender == portal.as_deref() => {
                    if !header.path().is_some_and(|p| p.as_str() == handle || p.as_str() == given.as_str()) {
                        continue;
                    }
                    let (code, results): (u32, HashMap<String, OwnedValue>) = message.body().deserialize()?;
                    // 1: canceled; 2: ended in some other way, with nothing chosen
                    if code != 0 {
                        return Ok(Answer::Canceled);
                    }
                    let uris = results.get("uris").and_then(|v| Vec::<String>::try_from(v.clone()).ok()).unwrap_or_default();
                    return Ok(uris.first().and_then(|u| local_path(u)).map_or(Answer::Elsewhere, Answer::Picked));
                }
                (Some(DBUS), Some("NameOwnerChanged")) if sender == Some(DBUS) => {
                    // it ended, or another one took its place: this question is lost
                    let (_, old, _): (String, String, String) = message.body().deserialize()?;
                    if portal.as_ref() == Some(&old) {
                        return Ok(Answer::NoPortal);
                    }
                }
                _ => {}
            }
        }
        Ok(Answer::NoPortal)
    }

    /// The path of a `file://` address on this computer, its `%XX` decoded.
    fn local_path(uri: &str) -> Option<PathBuf> {
        let rest = uri.strip_prefix("file://")?;
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        if !rest.starts_with('/') {
            return None;
        }
        let (b, mut out, mut i) = (rest.as_bytes(), Vec::with_capacity(rest.len()), 0);
        while i < b.len() {
            if b[i] == b'%' {
                let hex = b.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit))?;
                out.push(u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?);
                i += 3;
            } else {
                out.push(b[i]);
                i += 1;
            }
        }
        Some(OsString::from_vec(out).into())
    }

    #[test]
    fn addresses_become_paths() {
        let p = |s: &str| local_path(s);
        assert_eq!(p("file:///home/a/My%20Backup%20(1).tgz"), Some("/home/a/My Backup (1).tgz".into()));
        assert_eq!(p("file://localhost/a/%C3%A9"), Some("/a/é".into()));
        assert_eq!(p("file:///a%2"), None);
        assert_eq!(p("file:///a%+1"), None);
        assert_eq!(p("file://elsewhere/a"), None);
        assert_eq!(p("https://example.org/a"), None);
    }
}
