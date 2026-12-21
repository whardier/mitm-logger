//! A hook that exists only when the `test-support` feature is enabled.
//!
//! `run` does not capture traffic yet, so a process test cannot make the binary land a
//! Batch_File. When the environment variable named by `TRIGGER_ENV` holds a path, this hook
//! polls that path. Each time the file exists, the hook deletes it and appends one synthetic
//! `session_close` Record to the Spool_Writer, which lands a Batch_File and appends a
//! Journal_Line when the run uses `--batch-record-limit 1`.
//!
//! Only dev-dependencies enable the feature (the self dev-dependency of `Cargo.toml`), so a
//! release or default build contains none of this code. Nothing here changes what `run` does
//! when the variable is unset.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use mitm_ports::{Clock, FileSystem};
use mitm_record::NormalizedHost;
use mitm_record::ids::{IdGenerator, SpoolTimestamp};
use mitm_record::record::Record;
use mitm_record::session::{SessionClose, SessionEndReason};
use mitm_spool::SpoolHandle;

/// The environment variable that names the trigger file.
pub const TRIGGER_ENV: &str = "MITM_LOGGER_TEST_LAND_TRIGGER";

/// How often the trigger file is looked for.
const POLL: Duration = Duration::from_millis(20);

/// Starts the polling task when `TRIGGER_ENV` is set. It ends with the runtime.
pub fn spawn<F, C>(handle: SpoolHandle<F>, ids: Arc<IdGenerator>, clock: Arc<C>)
where
    F: FileSystem + 'static,
    C: Clock + 'static,
{
    let Some(trigger) = std::env::var_os(TRIGGER_ENV).map(PathBuf::from) else {
        return;
    };
    tokio::spawn(async move {
        let mut sequence = 0_u64;
        loop {
            if std::fs::remove_file(&trigger).is_ok() {
                match SpoolTimestamp::from_system_time(clock.now()) {
                    Ok(capture_time) => {
                        handle.append(Record::SessionClose(SessionClose {
                            capture_time,
                            session_id: ids.next(),
                            host: NormalizedHost::from_normalized(b"test.example".to_vec()),
                            sequence,
                            exchange_count: 0,
                            end_reason: SessionEndReason::Shutdown,
                            error: None,
                        }));
                        sequence += 1;
                    }
                    Err(error) => tracing::error!(%error, "test hook: unusable clock reading"),
                }
            }
            clock.sleep(POLL).await;
        }
    });
}
