pub mod config;
pub mod control;
pub mod health;
pub mod logging;
pub mod media;
pub mod preflight;
pub mod probe;
pub mod secret;
pub mod supervisor;
pub mod telemetry;
pub mod termination;

#[doc(hidden)]
#[path = "../ffi/av/mod.rs"]
pub mod ffi_av;

#[doc(hidden)]
#[path = "../ffi/srt/mod.rs"]
pub mod ffi_srt;

#[doc(hidden)]
#[path = "../ffi/epoll.rs"]
pub mod ffi_epoll;

#[doc(hidden)]
#[path = "../ffi/net.rs"]
pub mod ffi_net;

pub mod ffi {
    pub use crate::ffi_av as av;
    pub use crate::ffi_epoll as epoll;
    pub use crate::ffi_net as net;
    pub use crate::ffi_srt as srt;
}
