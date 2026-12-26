// serde_json's build.rs writes this module to $OUT_DIR/private.rs; the template
// is the PRIVATE constant in serde_json 1.0.157's build.rs. rust_crate.bzl
// substitutes {{version_patch}} from the pinned version.
#[doc(hidden)]
pub mod __private{{version_patch}} {
    #[allow(unused_imports)]
    #[doc(hidden)]
    pub use crate::private::*;
}
