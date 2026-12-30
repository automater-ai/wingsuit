// SPDX-License-Identifier: Apache-2.0
//! Opt-in Linux D-Bus calls returning a single Unix descriptor.
use super::{read_wire_message, Connection, DbusError, Value};
use std::{
    io::{self, Read},
    mem::size_of,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    os::unix::net::UnixStream,
    time::Duration,
};

impl Connection {
    pub fn connect_with_fds(addr: &str, timeout: Duration) -> Result<Self, DbusError> {
        Self::connect(addr, Some(timeout), true)
    }

    /// Only accept a reply from the specific service instance we called.
    pub fn call_method_fd(
        &mut self, owner: &str, path: &str, interface: &str, member: &str, args: &[Value],
    ) -> Result<OwnedFd, DbusError> {
        if !owner.starts_with(':') {
            return Err(DbusError::Protocol("the descriptor requires a unique D-Bus owner".into()));
        }
        let serial = self.call_method_noreply(owner, path, interface, member, args)?;
        loop {
            let mut input = Receiver { socket: &self.stream, fds: vec![] };
            let (message, descriptor) = read_wire_message(&mut input, true)?;
            if message.reply_serial != Some(serial) {
                if input.fds.is_empty() && !descriptor {
                    self.pending_incoming.push_back(message);
                }
                continue;
            }
            if message.msg_type != 2 || message.sender.as_deref() != Some(owner)
                || !descriptor || input.fds.len() != 1
            {
                return Err(DbusError::Protocol("expected one descriptor from the called service".into()));
            }
            return Ok(input.fds.remove(0));
        }
    }
}

/// Never read across a message boundary. Retain ownership of *all* received
/// descriptors until validation so even malformed or truncated replies close them.
struct Receiver<'a> {
    socket: &'a UnixStream,
    fds: Vec<OwnedFd>,
}

impl Read for Receiver<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut ancillary = [0usize; 8];
        let mut iov = libc::iovec { iov_base: buf.as_mut_ptr().cast(), iov_len: buf.len() };
        // SAFETY: msghdr contains pointers and integers and starts empty. Both
        // buffers live throughout recvmsg. The kernel supplies the cmsghdr bounds,
        // and each newly received descriptor is adopted exactly once.
        unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            msg.msg_control = ancillary.as_mut_ptr().cast();
            msg.msg_controllen = std::mem::size_of_val(&ancillary) as _;
            let n = libc::recvmsg(self.socket.as_raw_fd(), &mut msg, libc::MSG_CMSG_CLOEXEC);
            if n < 0 { return Err(io::Error::last_os_error()) }
            let mut hdr = libc::CMSG_FIRSTHDR(&msg);
            while !hdr.is_null() {
                if (*hdr).cmsg_level == libc::SOL_SOCKET && (*hdr).cmsg_type == libc::SCM_RIGHTS {
                    let bytes = ((*hdr).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize);
                    let fds = libc::CMSG_DATA(hdr).cast::<libc::c_int>();
                    for i in 0..bytes / size_of::<libc::c_int>() {
                        self.fds.push(OwnedFd::from_raw_fd(fds.add(i).read_unaligned()));
                    }
                }
                hdr = libc::CMSG_NXTHDR(&msg, hdr);
            }
            if msg.msg_flags & libc::MSG_CTRUNC != 0 || self.fds.len() > 1 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected D-Bus file descriptors"));
            }
            Ok(n as usize)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{marshal_value, pad_to};
    use std::{io::Write, sync::atomic::AtomicU32};

    fn reply(sender: &str, count: u32, index: u32) -> Vec<u8> {
        let field = |key, val| Value::Struct(vec![Value::Byte(key), Value::Variant(Box::new(val))]);
        let fields = vec![
            field(5, Value::Uint32(10)),
            field(7, Value::String(sender.into())),
            field(8, Value::Signature("h".into())),
            field(9, Value::Uint32(count)),
        ];
        let mut bytes = vec![b'l', 2, 0, 1, 4, 0, 0, 0, 1, 0, 0, 0];
        marshal_value(&mut bytes, &Value::Array("(yv)".into(), fields));
        pad_to(&mut bytes, 8);
        bytes.extend_from_slice(&index.to_le_bytes());
        bytes
    }

    fn call(mut bytes: Vec<u8>, count: usize) -> Result<OwnedFd, DbusError> {
        let (stream, peer) = UnixStream::pair().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut conn = Connection {
            stream, serial: AtomicU32::new(10), pending_incoming: Default::default(), unique_name: ":1.1".into(),
        };
        let (source, mut writer) = UnixStream::pair().unwrap();
        writer.write_all(b"frame").unwrap();
        let mut ancillary = [0usize; 8];
        let mut iov = libc::iovec { iov_base: bytes.as_mut_ptr().cast(), iov_len: bytes.len() };
        assert!(count <= 2);
        // SAFETY: Two ints and the header fit in ancillary. The source and all
        // buffers remain live through sendmsg, which copies the descriptors.
        unsafe {
            let mut msg: libc::msghdr = std::mem::zeroed();
            msg.msg_iov = &mut iov;
            msg.msg_iovlen = 1;
            if count > 0 {
                let len = (count * size_of::<libc::c_int>()) as u32;
                msg.msg_control = ancillary.as_mut_ptr().cast();
                msg.msg_controllen = libc::CMSG_SPACE(len) as _;
                let hdr = libc::CMSG_FIRSTHDR(&msg);
                (*hdr).cmsg_type = libc::SCM_RIGHTS;
                (*hdr).cmsg_level = libc::SOL_SOCKET;
                (*hdr).cmsg_len = libc::CMSG_LEN(len) as _;
                for i in 0..count {
                    libc::CMSG_DATA(hdr).cast::<libc::c_int>().add(i).write_unaligned(source.as_raw_fd());
                }
            }
            assert_eq!(libc::sendmsg(peer.as_raw_fd(), &msg, 0), bytes.len() as isize);
        }
        conn.call_method_fd(":1.2", "/test", "org.example.Test", "Open", &[])
    }

    #[test]
    fn receives_a_single_handle_from_the_expected_owner() {
        let fd = call(reply(":1.2", 1, 0), 1).unwrap();
        let mut text = String::new();
        UnixStream::from(fd).read_to_string(&mut text).unwrap();
        assert_eq!(text, "frame");
    }

    #[test]
    fn rejects_foreign_missing_extra_and_misindexed_handles() {
        assert!(call(reply(":1.3", 1, 0), 1).is_err());
        assert!(call(reply(":1.2", 1, 0), 0).is_err());
        assert!(call(reply(":1.2", 1, 0), 2).is_err());
        assert!(call(reply(":1.2", 2, 0), 1).is_err());
        assert!(call(reply(":1.2", 1, 1), 1).is_err());
    }
}
