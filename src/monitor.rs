use crate::{SnapshotSummary, Vault};
use anyhow::{Context, Result};
use notify::{RecursiveMode, Watcher};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

const QUIET: Duration = Duration::from_millis(500);
const MAX_BURST: Duration = Duration::from_secs(2);
const RECONCILE: Duration = Duration::from_secs(45);
const RETRY: Duration = Duration::from_secs(2);

type Outcome = std::result::Result<Option<SnapshotSummary>, String>;

pub struct Monitor {
    results: Receiver<Outcome>,
    stop: Arc<AtomicBool>,
    wake: SyncSender<()>,
}

impl Monitor {
    pub fn start(vault: Vault) -> Result<Self> {
        let (wake, events) = mpsc::sync_channel(1);
        let (send, results) = mpsc::sync_channel(32);
        let callback_wake = wake.clone();
        let callback_send = send.clone();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| match event {
                Ok(event) if !event.kind.is_access() || event.need_rescan() => {
                    let _ = callback_wake.try_send(());
                }
                Ok(_) => {}
                Err(error) => {
                    let _ = callback_send.try_send(Err(format!("File watcher: {error}")));
                    let _ = callback_wake.try_send(());
                }
            })
            .context("start the file watcher")?;
        watcher
            .watch(vault.root(), RecursiveMode::Recursive)
            .context("watch the protected folder")?;

        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        thread::Builder::new()
            .name("beforeline-monitor".into())
            .spawn(move || {
                let _watcher = watcher;
                record_changes(&vault, &events, &send, &worker_stop);
            })
            .context("start the file recorder")?;
        Ok(Self {
            results,
            stop,
            wake,
        })
    }

    pub fn try_event(&self) -> Option<Outcome> {
        self.results.try_recv().ok()
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.wake.try_send(());
    }
}

fn record_changes(
    vault: &Vault,
    events: &Receiver<()>,
    send: &SyncSender<Outcome>,
    stop: &AtomicBool,
) {
    let mut deadline = Instant::now();
    let mut burst_started = None;
    while !stop.load(Ordering::Relaxed) {
        match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(()) => {
                let now = Instant::now();
                let start = *burst_started.get_or_insert(now);
                deadline = (now + QUIET).min(start + MAX_BURST);
                if now < deadline {
                    continue;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let result = vault.checkpoint("Automatic checkpoint", false);
        deadline = Instant::now() + if result.is_ok() { RECONCILE } else { RETRY };
        burst_started = None;
        match result {
            Ok(Some(snapshot)) => {
                let _ = send.try_send(Ok(Some(snapshot)));
            }
            Ok(None) => {}
            Err(error) => {
                let _ = send.try_send(Err(format!("{error:#}")));
            }
        }
    }
}
