//! Small safe wrapper over the socket options the control transport needs.
//!
//! The only `unsafe` here is the `setsockopt` call itself; callers pass a live
//! [`TcpStream`] and receive a plain [`io::Result`].

use std::io;
use std::net::TcpStream;
use std::os::fd::AsRawFd;

/// Set `SO_SNDBUF` on an established TCP socket.
///
/// The kernel may round or double the requested size; it is a tuning hint, not
/// an exact bound. Used by the control transport so constrained tests can
/// observe `WouldBlock` deterministically.
pub fn set_send_buffer(stream: &TcpStream, bytes: usize) -> io::Result<()> {
    let size = libc::c_int::try_from(bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "send buffer too large"))?;
    // SAFETY: `stream` owns a live fd for the duration of the call, and the
    // option buffer points at a valid `c_int` of the declared length.
    let rc = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&raw const size).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
