// serde's build.rs writes this module to $OUT_DIR/private.rs; the template is
// the PRIVATE constant in serde 1.0.229's build.rs. rust_crate.bzl substitutes
// {{version_patch}} from the pinned version, producing the __private patch module today.
#[doc(hidden)]
pub mod __private{{version_patch}} {
    #[doc(hidden)]
    pub use crate::private::*;
}
use serde_core::__private{{version_patch}} as serde_core_private;
