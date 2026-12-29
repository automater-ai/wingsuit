// SPDX-License-Identifier: Apache-2.0
//! The switch of a Linux desktop that browsers wait for. Most apps show Control their buttons and
//! fields anyway. Browsers, and apps that are made like one, do only with this on: Firefox from
//! then on, Chromium and Electron once they start again. Only a click of the person may turn it on: it is a setting of their desktop.

use automater_std::err::Result;

/// `None`: another system, or this desktop has no such switch.
pub fn accessibility_on() -> Option<bool> {
    #[cfg(target_os = "linux")]
    return linux::is_on();
    #[cfg(not(target_os = "linux"))]
    None
}

/// It stays on after the next login. Most apps that are open by then have to start again.
pub fn turn_on_accessibility() -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::turn_on();
    #[cfg(not(target_os = "linux"))]
    automater_std::err::bail!("only a Linux desktop has this switch")
}

#[cfg(target_os = "linux")]
mod linux {
    use automater_std::{
        dbus::{Connection, Value},
        err::{Context as _, Result},
    };
    use std::time::Duration;

    fn call(member: &str, value: Option<Value>) -> Result<Vec<Value>> {
        let session = std::env::var("DBUS_SESSION_BUS_ADDRESS").context("there is no session bus")?;
        let mut session = Connection::connect_within(&session, Duration::from_secs(1))?;
        let mut body = ["org.a11y.Status", "IsEnabled"].map(|name| Value::String(name.into())).to_vec();
        body.extend(value);
        Ok(session.call_method("org.a11y.Bus", "/org/a11y/bus", "org.freedesktop.DBus.Properties", member, &body)?)
    }

    pub(super) fn is_on() -> Option<bool> {
        match call("Get", None).ok()?.first()? {
            Value::Variant(value) => match **value {
                Value::Bool(is_on) => Some(is_on),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn turn_on() -> Result<()> {
        call("Set", Some(Value::Variant(Box::new(Value::Bool(true))))).map(drop)
    }
}
