// thiserror's build.rs writes this module to $OUT_DIR/private.rs; the template
// is the PRIVATE constant in thiserror build.rs. rust_crate.bzl substitutes
// {{version_patch}} from the pinned version (the current patch component). The source patch
// redirects the `include!` here so no build script runs under Bazel.
#[doc(hidden)]
pub mod __private{{version_patch}} {
    #[doc(hidden)]
    pub use crate::private::*;
}
