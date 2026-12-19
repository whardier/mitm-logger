//! `cargo xtask check`: architecture and policy checks for the workspace.
//!
//! Loads `cargo metadata` and `policy/allowed-deps.toml`, runs every registered check, prints each
//! violation with its file and rule, and exits non-zero when any rule fails.

mod allow;
mod allow_check;
#[cfg(test)]
mod allow_check_props;
mod graph;
mod manifest;
mod policy;
mod report;
mod scan;

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use cargo_metadata::{Metadata, MetadataCommand};

use crate::allow::{AllowList, AllowListError};
use crate::report::Violation;

const ALLOW_LIST_PATH: &str = "policy/allowed-deps.toml";

/// Everything a check reads.
pub struct Context {
    pub root: PathBuf,
    pub metadata: Metadata,
    pub allow: AllowList,
}

#[derive(Debug)]
enum XtaskError {
    Usage(String),
    Metadata(cargo_metadata::Error),
    AllowList(AllowListError),
}

impl fmt::Display for XtaskError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            XtaskError::Usage(message) => write!(f, "{message}"),
            XtaskError::Metadata(source) => write!(f, "cannot load cargo metadata: {source}"),
            XtaskError::AllowList(source) => write!(f, "{source}"),
        }
    }
}

impl std::error::Error for XtaskError {}

impl From<cargo_metadata::Error> for XtaskError {
    fn from(source: cargo_metadata::Error) -> Self {
        XtaskError::Metadata(source)
    }
}

impl From<AllowListError> for XtaskError {
    fn from(source: AllowListError) -> Self {
        XtaskError::AllowList(source)
    }
}

/// The workspace root: the parent of this crate's directory.
fn workspace_root() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .map_or_else(|| manifest_dir.to_path_buf(), Path::to_path_buf)
}

fn load_context() -> Result<Context, XtaskError> {
    let root = workspace_root();
    let metadata = MetadataCommand::new()
        .manifest_path(root.join("Cargo.toml"))
        .exec()?;
    let allow = AllowList::load(&root.join(ALLOW_LIST_PATH))?;
    Ok(Context {
        root,
        metadata,
        allow,
    })
}

/// Every registered check, in report order. Later tasks append their checks here.
fn run_checks(context: &Context) -> Vec<Violation> {
    let mut violations = Vec::new();
    let manifests = allow_check::crate_deps(&context.metadata, &context.root);
    violations.extend(allow_check::check_allow_list(&manifests, &context.allow));
    violations.extend(manifest::check_workspace(context));
    violations.extend(scan::check_sources(context));
    violations.extend(policy::check_policy(context));
    violations
}

fn check() -> Result<bool, XtaskError> {
    let context = load_context()?;
    let violations = run_checks(&context);
    for violation in &violations {
        eprintln!("{violation}");
    }
    if violations.is_empty() {
        println!("xtask check: ok");
    } else {
        eprintln!("xtask check: {} violation(s)", violations.len());
    }
    Ok(violations.is_empty())
}

fn run(args: &[String]) -> Result<bool, XtaskError> {
    match args.first().map(String::as_str) {
        Some("check") if args.len() == 1 => check(),
        _ => Err(XtaskError::Usage("usage: cargo xtask check".to_string())),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("xtask: {error}");
            ExitCode::from(2)
        }
    }
}
