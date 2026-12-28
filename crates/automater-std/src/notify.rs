//! OS desktop notifications replacing `notify-rust`.
//!
//! - Linux: `org.freedesktop.Notifications.Notify` over `crate::dbus`
//! - Windows: `Shell_NotifyIconW` (`NIF_INFO`) via `windows-sys`
//! - macOS: `osascript` `display notification`

use std::fmt;
use std::time::Duration;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Urgency {
    Low = 0,
    Normal = 1,
    Critical = 2,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Hint {
    Category(String),
    Resident(bool),
    Transient(bool),
    Custom(String, String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NotificationResponse {
    Default,
    Action(String),
    Reply(String),
    Closed(u32),
}

#[derive(Clone, Debug)]
pub struct Notification {
    pub appname: String,
    pub replaces_id: u32,
    pub summary: String,
    pub body: String,
    pub icon: String,
    pub actions: Vec<String>,
    pub hints: Vec<Hint>,
    pub timeout_ms: i32,
    pub urgency: Urgency,
}

pub struct NotificationHandle {
    id: u32,
    #[cfg(target_os = "linux")]
    conn: Option<crate::dbus::Connection>,
}

impl NotificationHandle {
    pub fn id(&self) -> u32 {
        self.id
    }

    pub fn wait_for_response<F>(self, on_response: F) -> Result<(), Error>
    where
        F: FnOnce(&NotificationResponse),
    {
        #[cfg(target_os = "linux")]
        {
            if let Some(mut conn) = self.conn {
                use crate::dbus::Value;
                const MSG_TYPE_SIGNAL: u8 = 4;
                let _ = conn.call_method(
                    "org.freedesktop.DBus",
                    "/org/freedesktop/DBus",
                    "org.freedesktop.DBus",
                    "AddMatch",
                    &[Value::String(
                        "type='signal',interface='org.freedesktop.Notifications'".into(),
                    )],
                );
                let _ = conn.set_read_timeout(Some(Duration::from_secs(300)));
                while let Ok(msg) = conn.read_next() {
                    if msg.msg_type != MSG_TYPE_SIGNAL
                        || msg.interface.as_deref() != Some("org.freedesktop.Notifications")
                    {
                        continue;
                    }
                    match msg.member.as_deref() {
                        Some("ActionInvoked") => {
                            if let [Value::Uint32(id), Value::String(action_key)] =
                                msg.body.as_slice()
                            {
                                if *id == self.id {
                                    let resp = if action_key == "default" {
                                        NotificationResponse::Default
                                    } else {
                                        NotificationResponse::Action(action_key.clone())
                                    };
                                    on_response(&resp);
                                    return Ok(());
                                }
                            }
                        }
                        Some("NotificationClosed") => {
                            if let Some(Value::Uint32(id)) = msg.body.first() {
                                if *id == self.id {
                                    let reason = match msg.body.get(1) {
                                        Some(Value::Uint32(r)) => *r,
                                        _ => 0,
                                    };
                                    on_response(&NotificationResponse::Closed(reason));
                                    return Ok(());
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let _ = on_response;
        Ok(())
    }
}

pub fn get_capabilities() -> Result<Vec<String>, Error> {
    #[cfg(target_os = "linux")]
    {
        let mut conn = crate::dbus::Connection::session().map_err(|e| Error(e.to_string()))?;
        let reply = conn
            .call_method(
                "org.freedesktop.Notifications",
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "GetCapabilities",
                &[],
            )
            .map_err(|e| Error(e.to_string()))?;
        if let Some(crate::dbus::Value::Array(_, items)) = reply.first() {
            return Ok(items
                .iter()
                .filter_map(|v| match v {
                    crate::dbus::Value::String(s) => Some(s.clone()),
                    _ => None,
                })
                .collect());
        }
        Ok(Vec::new())
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(Vec::new())
    }
}

#[derive(Debug)]
pub struct Error(String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl Default for Notification {
    fn default() -> Self {
        Self::new()
    }
}

impl Notification {
    pub fn new() -> Self {
        Self {
            appname: "Automater".into(),
            replaces_id: 0,
            summary: String::new(),
            body: String::new(),
            icon: String::new(),
            actions: Vec::new(),
            hints: Vec::new(),
            timeout_ms: -1,
            urgency: Urgency::Normal,
        }
    }

    pub fn appname(&mut self, appname: &str) -> &mut Self {
        self.appname = appname.to_string();
        self
    }

    pub fn app_id(&mut self, app_id: &str) -> &mut Self {
        self.appname = app_id.to_string();
        self
    }

    pub fn id(&mut self, id: u32) -> &mut Self {
        self.replaces_id = id;
        self
    }

    pub fn summary(&mut self, summary: &str) -> &mut Self {
        self.summary = summary.to_string();
        self
    }

    pub fn body(&mut self, body: &str) -> &mut Self {
        self.body = body.to_string();
        self
    }

    pub fn icon(&mut self, icon: &str) -> &mut Self {
        self.icon = icon.to_string();
        self
    }

    pub fn action(&mut self, identifier: &str, label: &str) -> &mut Self {
        self.actions.push(identifier.to_string());
        self.actions.push(label.to_string());
        self
    }

    pub fn hint(&mut self, hint: Hint) -> &mut Self {
        self.hints.push(hint);
        self
    }

    pub fn timeout(&mut self, timeout: Duration) -> &mut Self {
        self.timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        self
    }

    pub fn urgency(&mut self, urgency: Urgency) -> &mut Self {
        self.urgency = urgency;
        self
    }

    pub fn show(&self) -> Result<NotificationHandle, Error> {
        platform::show(self)
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{Error, Hint, Notification, NotificationHandle};
    use crate::dbus::{Connection, Value};

    pub(super) fn show(n: &Notification) -> Result<NotificationHandle, Error> {
        let mut conn = Connection::session().map_err(|e| Error(e.to_string()))?;
        let mut hint_pairs = vec![(
            Value::String("urgency".into()),
            Value::Variant(Box::new(Value::Byte(n.urgency as u8))),
        )];
        for h in &n.hints {
            match h {
                Hint::Category(cat) => hint_pairs.push((
                    Value::String("category".into()),
                    Value::Variant(Box::new(Value::String(cat.clone()))),
                )),
                Hint::Resident(v) => hint_pairs.push((
                    Value::String("resident".into()),
                    Value::Variant(Box::new(Value::Bool(*v))),
                )),
                Hint::Transient(v) => hint_pairs.push((
                    Value::String("transient".into()),
                    Value::Variant(Box::new(Value::Bool(*v))),
                )),
                Hint::Custom(k, v) => hint_pairs.push((
                    Value::String(k.clone()),
                    Value::Variant(Box::new(Value::String(v.clone()))),
                )),
            }
        }
        let hints = Value::Dict("s".into(), "v".into(), hint_pairs);
        let actions = Value::Array(
            "s".into(),
            n.actions.iter().cloned().map(Value::String).collect(),
        );
        let reply = conn
            .call_method(
                "org.freedesktop.Notifications",
                "/org/freedesktop/Notifications",
                "org.freedesktop.Notifications",
                "Notify",
                &[
                    Value::String(n.appname.clone()),
                    Value::Uint32(n.replaces_id),
                    Value::String(n.icon.clone()),
                    Value::String(n.summary.clone()),
                    Value::String(n.body.clone()),
                    actions,
                    hints,
                    Value::Int32(n.timeout_ms),
                ],
            )
            .map_err(|e| Error(e.to_string()))?;
        let id = match reply.first() {
            Some(Value::Uint32(v)) => *v,
            _ => n.replaces_id,
        };
        Ok(NotificationHandle {
            id,
            conn: Some(conn),
        })
    }
}

#[cfg(windows)]
mod platform {
    use super::{Error, Notification, NotificationHandle, Urgency};
    use windows_sys::Win32::UI::Shell::{
        Shell_NotifyIconW, NIF_INFO, NIIF_ERROR, NIIF_INFO, NIIF_NONE, NIM_ADD, NIM_DELETE,
        NOTIFYICONDATAW,
    };

    fn copy_wide(dst: &mut [u16], src: &str) {
        let mut i = 0;
        for w in src.encode_utf16() {
            if i + 1 >= dst.len() {
                break;
            }
            dst[i] = w;
            i += 1;
        }
        if !dst.is_empty() {
            dst[i] = 0;
        }
    }

    pub(super) fn show(n: &Notification) -> Result<NotificationHandle, Error> {
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.uID = if n.replaces_id != 0 { n.replaces_id } else { 0x4155_544F };
        nid.uFlags = NIF_INFO;
        copy_wide(&mut nid.szInfoTitle, &n.summary);
        copy_wide(&mut nid.szInfo, &n.body);
        nid.dwInfoFlags = match n.urgency {
            Urgency::Low => NIIF_NONE,
            Urgency::Normal => NIIF_INFO,
            Urgency::Critical => NIIF_ERROR,
        };
        let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
        if added == 0 {
            return Err(Error("Shell_NotifyIconW NIM_ADD failed".into()));
        }
        unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
        Ok(NotificationHandle { id: nid.uID })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{Error, Notification, NotificationHandle};
    use std::process::Command;

    pub(super) fn show(n: &Notification) -> Result<NotificationHandle, Error> {
        let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let script = format!(
            "display notification \"{}\" with title \"{}\"",
            esc(&n.body),
            esc(&n.summary)
        );
        let status = Command::new("osascript")
            .arg("-e")
            .arg(script)
            .status()
            .map_err(|e| Error(e.to_string()))?;
        if !status.success() {
            return Err(Error(format!("osascript exited with {status}")));
        }
        Ok(NotificationHandle { id: n.replaces_id })
    }
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
mod platform {
    use super::{Error, Notification, NotificationHandle};
    pub(super) fn show(_: &Notification) -> Result<NotificationHandle, Error> {
        Err(Error("desktop notifications unsupported on this target".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_sets_fields() {
        let mut n = Notification::new();
        n.appname("Automater")
            .summary("Hello")
            .body("World")
            .timeout(Duration::from_secs(3))
            .urgency(Urgency::Low);
        assert_eq!(n.summary, "Hello");
        assert_eq!(n.timeout_ms, 3000);
        assert_eq!(n.urgency, Urgency::Low);
    }
}
