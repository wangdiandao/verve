//! Optional local usage recording. The worker is the sole owner of its database.
use super::{AppCoordinator, now_unix_secs};
use crate::{CoreError, DetailedUsageDelta, UsageSubscription};
use std::{
    collections::VecDeque,
    ops::Range,
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::sync::oneshot;
use verve_config::{
    ConfigManager, SchemaDomain, UsageBatch, UsageBucket, UsageDetail, UsageDetailBucket,
    UsageDimension, UsagePeriod, UsageStore, UsageToken,
};
use verve_kernel::ProxyKernel;

const ENABLED: &str = "device:record_usage_v1";
const LIMIT: usize = 120;
const INTERVAL: Duration = Duration::from_secs(60);

/// Independent opt-ins, cleared on pause. Totals never include labels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UsageScope {
    /// Include application file names.
    pub processes: bool,
    /// Include DNS names.
    pub domains: bool,
}

impl UsageScope {
    fn value(self) -> &'static str {
        match (self.processes, self.domains) {
            (false, false) => "1",
            (true, false) => "process",
            (false, true) => "domain",
            (true, true) => "process+domain",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        let (processes, domains) = match value {
            "1" => (false, false),
            "process" => (true, false),
            "domain" => (false, true),
            "process+domain" => (true, true),
            _ => return None,
        };
        Some(Self { processes, domains })
    }
}

/// Device-local totals in UTC bucket order.
#[derive(Debug, Default)]
pub struct UsageHistory {
    /// True while the background recorder owns a connections lease.
    pub recording: bool,
    /// Active permissions on this device.
    pub scope: UsageScope,
    /// Retained totals, excluding empty intervals.
    pub buckets: Vec<UsageBucket>,
}

type Reply<T> = oneshot::Sender<Result<T, CoreError>>;
enum Request {
    Query(UsagePeriod, Range<i64>, Reply<UsageHistory>),
    Details(
        UsagePeriod,
        Range<i64>,
        UsageDimension,
        Reply<Vec<UsageDetailBucket>>,
    ),
    Scope(UsageScope, Reply<()>),
    Clear(Reply<()>),
    Stop(Reply<()>),
}

pub(super) struct Recorder(mpsc::Sender<Request>);
struct Writer {
    store: UsageStore,
    token: UsageToken,
    session: u128,
    sequence: u64,
    pending: VecDeque<(UsageBatch, Vec<UsageDetail>)>,
    lost: u64,
}
impl Writer {
    fn new(store: UsageStore) -> Result<Self, CoreError> {
        let token = store.token()?;
        let session = rand::random();
        Ok(Self {
            store,
            token,
            session,
            sequence: 0,
            pending: VecDeque::new(),
            lost: 0,
        })
    }
    fn commit(&mut self, deltas: Vec<DetailedUsageDelta>) -> Result<(), CoreError> {
        for DetailedUsageDelta {
            totals: delta,
            processes,
            domains,
        } in deltas
        {
            if self.pending.len() == LIMIT
                && let Some((dropped, _)) = self.pending.pop_front()
            {
                self.lost = self.lost.saturating_add(dropped.gaps).saturating_add(1);
            }
            self.sequence += 1;
            let details = [
                (UsageDimension::Process, processes),
                (UsageDimension::Domain, domains),
            ]
            .into_iter()
            .flat_map(|(dimension, rows)| {
                rows.into_iter().map(move |row| UsageDetail {
                    dimension,
                    label: row.label,
                    upload_bytes: row.upload_bytes,
                    download_bytes: row.download_bytes,
                })
            })
            .collect();
            self.pending.push_back((
                UsageBatch {
                    token: self.token,
                    session_id: self.session,
                    kernel_generation: delta.kernel_generation,
                    sequence: self.sequence,
                    observed_at_unix_secs: delta.observed_at_unix_secs,
                    upload_bytes: delta.upload_bytes,
                    download_bytes: delta.download_bytes,
                    gaps: delta.gaps,
                },
                details,
            ));
        }
        let now = now_unix_secs();
        while let Some((batch, details)) = self.pending.front_mut() {
            batch.gaps = batch.gaps.saturating_add(std::mem::take(&mut self.lost));
            self.store.record_with_details(batch, details, now)?;
            self.pending.pop_front();
        }
        Ok(())
    }
    fn run(
        mut self,
        mut sampler: UsageSubscription,
        mut scope: UsageScope,
        rx: mpsc::Receiver<Request>,
    ) {
        let mut deadline = Instant::now() + INTERVAL;
        loop {
            match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(Request::Query(period, range, reply)) => {
                    let result = self.commit(sampler.flush_detailed()).and_then(|()| {
                        Ok(UsageHistory {
                            recording: true,
                            scope,
                            buckets: self.store.query(period, range)?,
                        })
                    });
                    let _ = reply.send(result);
                }
                Ok(Request::Details(period, range, dimension, reply)) => {
                    let result = self
                        .commit(sampler.flush_detailed())
                        .and_then(|()| Ok(self.store.query_details(period, range, dimension)?));
                    let _ = reply.send(result);
                }
                Ok(Request::Scope(next, reply)) => {
                    if next != scope {
                        // A failed write stays queued and cannot block revocation.
                        if self.commit(sampler.flush_detailed()).is_err() {
                            tracing::warn!("local usage write deferred");
                        }
                        sampler.set_details(next.processes, next.domains);
                        scope = next;
                    }
                    let _ = reply.send(Ok(()));
                }
                Ok(Request::Clear(reply)) => {
                    let result = self
                        .store
                        .clear()
                        .map(|token| {
                            self.token = token;
                            self.pending.clear();
                            self.lost = 0;
                            sampler.reset();
                        })
                        .map_err(CoreError::from);
                    let _ = reply.send(result);
                }
                Ok(Request::Stop(reply)) => {
                    let _ = reply.send(self.commit(sampler.finish_detailed()));
                    break;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = self.commit(sampler.finish_detailed());
                    break;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.commit(sampler.flush_detailed()).is_err() {
                        tracing::warn!("local usage write deferred");
                    }
                    deadline = Instant::now() + INTERVAL;
                }
            }
        }
    }
}

impl Recorder {
    // Start the write before restoring the OS proxy, then join within the remaining deadline.
    pub(super) fn begin_stop(self) -> oneshot::Receiver<Result<(), CoreError>> {
        let (tx, rx) = oneshot::channel();
        let _ = self.0.send(Request::Stop(tx));
        rx
    }

    async fn request<T>(&self, make: impl FnOnce(Reply<T>) -> Request) -> Result<T, CoreError> {
        let (tx, rx) = oneshot::channel();
        self.0
            .send(make(tx))
            .map_err(|_| CoreError::ChannelClosed)?;
        rx.await.map_err(|_| CoreError::ChannelClosed)?
    }
}

async fn offline<T: Send + Default + 'static>(
    config: ConfigManager,
    action: impl FnOnce(&mut UsageStore) -> Result<T, CoreError> + Send + 'static,
) -> Result<T, CoreError> {
    tokio::task::spawn_blocking(move || {
        if !config
            .root_dir()
            .join(SchemaDomain::UsageDb.as_str())
            .try_exists()
            .map_err(verve_config::ConfigError::from)?
        {
            return Ok(T::default());
        }
        action(&mut config.open_usage_store(now_unix_secs())?)
    })
    .await
    .map_err(|_| CoreError::ChannelClosed)?
}

impl<K: ProxyKernel> AppCoordinator<K> {
    pub(super) async fn resume_usage(&mut self) {
        if let Ok(Some((value, _))) = self.state_store.get_kv_meta(ENABLED)
            && let Some(scope) = UsageScope::parse(&value)
            && self.start_usage(scope).await.is_err()
        {
            tracing::warn!("could not resume local usage recording");
        }
    }
    async fn start_usage(&mut self, scope: UsageScope) -> Result<(), CoreError> {
        if self.usage.is_some() {
            return Ok(());
        }
        let config = self.config_manager.clone();
        let writer = tokio::task::spawn_blocking(move || {
            Writer::new(config.open_usage_store(now_unix_secs())?)
        })
        .await
        .map_err(|_| CoreError::ChannelClosed)??;
        let mut sampler = self
            .telemetry
            .subscribe_usage()
            .ok_or_else(|| CoreError::InvalidInput("Usage recorder already active".into()))?;
        sampler.set_details(scope.processes, scope.domains);
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("verve-usage".into())
            .spawn(move || writer.run(sampler, scope, rx))
            .map_err(verve_config::ConfigError::from)?;
        self.usage = Some(Recorder(tx));
        Ok(())
    }
    pub(super) async fn set_usage_recording(&mut self, enabled: bool) -> Result<(), CoreError> {
        if enabled {
            if self.usage.is_some() {
                return Ok(());
            }
            self.start_usage(UsageScope::default()).await?;
            if let Err(err) = self.state_store.set_kv_meta(ENABLED, "1", now_unix_secs()) {
                self.stop_usage().await;
                return Err(err.into());
            }
        } else {
            self.state_store.delete_kv_meta(ENABLED)?;
            if let Some(recorder) = self.usage.take() {
                recorder.request(Request::Stop).await?;
            }
        }
        Ok(())
    }
    pub(super) async fn set_usage_scope(&mut self, scope: UsageScope) -> Result<(), CoreError> {
        let recorder = self
            .usage
            .as_ref()
            .ok_or_else(|| CoreError::InvalidInput("usage recording is off".into()))?;
        self.state_store
            .set_kv_meta(ENABLED, scope.value(), now_unix_secs())?;
        recorder.request(|reply| Request::Scope(scope, reply)).await
    }

    pub(super) async fn usage_details(
        &mut self,
        period: UsagePeriod,
        range: Range<i64>,
        dimension: UsageDimension,
    ) -> Result<Vec<UsageDetailBucket>, CoreError> {
        if let Some(recorder) = &self.usage {
            recorder
                .request(|reply| Request::Details(period, range, dimension, reply))
                .await
        } else {
            offline(self.config_manager.clone(), move |store| {
                Ok(store.query_details(period, range, dimension)?)
            })
            .await
        }
    }

    pub(super) async fn stop_usage(&mut self) {
        if let Some(recorder) = self.usage.take()
            && recorder.request(Request::Stop).await.is_err()
        {
            tracing::warn!("final usage batch could not be written");
        }
    }
    pub(super) async fn usage_history(
        &mut self,
        period: UsagePeriod,
        range: Range<i64>,
    ) -> Result<UsageHistory, CoreError> {
        if let Some(recorder) = &self.usage {
            recorder
                .request(|reply| Request::Query(period, range, reply))
                .await
        } else {
            offline(self.config_manager.clone(), move |store| {
                Ok(UsageHistory {
                    recording: false,
                    scope: UsageScope::default(),
                    buckets: store.query(period, range)?,
                })
            })
            .await
        }
    }
    pub(super) async fn clear_usage_history(&mut self) -> Result<(), CoreError> {
        if let Some(recorder) = &self.usage {
            recorder.request(Request::Clear).await
        } else {
            offline(self.config_manager.clone(), |store| {
                store.clear()?;
                Ok(())
            })
            .await
        }
    }
}
