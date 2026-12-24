/*!
Defines a super simple logger that works with the `log` crate.

We don't do anything fancy. We just need basic log levels and the ability to
print to stderr. We therefore avoid bringing in extra dependencies just for
this functionality.
*/

use std::path::Path;

use log::Log;

// Cargo supplies absolute source paths when rg is a dependency.
fn source_path(file: &str) -> &str {
    Path::new(file)
        .strip_prefix(env!("CARGO_MANIFEST_DIR"))
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(file)
}

/// The simplest possible logger that logs to stderr.
///
/// This logger does no filtering. Instead, it relies on the `log` crates
/// filtering via its global max_level setting.
#[derive(Debug)]
pub(crate) struct Logger(());

/// A singleton used as the target for an implementation of the `Log` trait.
const LOGGER: &'static Logger = &Logger(());

impl Logger {
    /// Create a new logger that logs to stderr and initialize it as the
    /// global logger. If there was a problem setting the logger, then an
    /// error is returned.
    pub(crate) fn init() -> Result<(), log::SetLoggerError> {
        log::set_logger(LOGGER)
    }
}

impl Log for Logger {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        // We set the log level via log::set_max_level, so we don't need to
        // implement filtering here.
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        let (prefix, target) = match record.target().strip_prefix("ripgrep::")
        {
            Some(module) => ("rg::", module),
            None => ("", record.target()),
        };
        match (record.file().map(source_path), record.line()) {
            (Some(file), Some(line)) => {
                eprintln_locked!(
                    "{}|{prefix}{target}|{}:{}: {}",
                    record.level(),
                    file,
                    line,
                    record.args()
                );
            }
            (Some(file), None) => {
                eprintln_locked!(
                    "{}|{prefix}{target}|{}: {}",
                    record.level(),
                    file,
                    record.args()
                );
            }
            _ => {
                eprintln_locked!(
                    "{}|{prefix}{target}: {}",
                    record.level(),
                    record.args()
                );
            }
        }
    }

    fn flush(&self) {
        // We use eprintln_locked! which is flushed on every call.
    }
}

#[test]
fn log_paths_are_relative_to_the_ripgrep_checkout() {
    let file = "crates/core/flags/config.rs";
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(file);
    assert_eq!(source_path(path.to_str().unwrap()), file);
    assert_eq!(source_path(file), file);
    assert_eq!(source_path("other/src/lib.rs"), "other/src/lib.rs");
}
