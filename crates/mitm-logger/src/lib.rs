//! The library target of `mitm-logger`, which holds nothing.
//!
//! The binary (`src/main.rs`) owns every module and the composition root. This target exists
//! only so that the self dev-dependency in `Cargo.toml`, which turns on the `test-support`
//! feature for the integration tests, names a package with a library target. Without one,
//! cargo warns "ignoring invalid dependency `mitm-logger` which is missing a lib target".
