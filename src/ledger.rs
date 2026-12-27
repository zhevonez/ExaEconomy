use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use exa_core::prelude::*;
use serde::{Deserialize, Serialize};

use crate::config::{CurrencyConfig, EconomyConfig, percent_to_bps};
#[cfg(feature = "pvault")]
use crate::mailbox::MailSource;
use crate::mailbox::MailboxService;

const MAX_IDEMPOTENCY_ENTRIES: usize = 2048;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerError {
    InsufficientFunds { have: Money, need: Money },
    InvalidAmount,
    AccountFrozen,
    MaxBalanceExceeded,
    PayDisabled,
    SameAccount,
    Busy,
    UnknownCurrency(String),
    BackendUnavailable(String),
    Storage(String),
}

impl fmt::Display for LedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InsufficientFunds { have, need } => {
                write!(f, "insufficient funds (have {}, need {})", have.minor(), need.minor())
            }
            Self::InvalidAmount => f.write_str("invalid amount"),
            Self::AccountFrozen => f.write_str("account is frozen"),
            Self::MaxBalanceExceeded => f.write_str("max balance exceeded"),
            Self::PayDisabled => f.write_str("recipient disabled incoming payments"),
            Self::SameAccount => f.write_str("cannot transfer to yourself"),
            Self::Busy => f.write_str("another transaction is already in flight"),
            Self::UnknownCurrency(cur) => write!(f, "unknown currency: {cur}"),
            Self::BackendUnavailable(msg) => write!(f, "ledger backend unavailable: {msg}"),
            Self::Storage(msg) => write!(f, "storage error: {msg}"),
        }
    }
}

impl LedgerError {
    #[must_use]
    pub fn into_ipc_error(self) -> IpcError {
        match self {
            Self::InsufficientFunds { .. } => IpcError::insufficient_funds(self.to_string()),
            Self::InvalidAmount => IpcError::invalid_amount(self.to_string()),
            Self::AccountFrozen | Self::PayDisabled | Self::SameAccount | Self::Busy => {
                IpcError::conflict(self.to_string())
            }
            Self::MaxBalanceExceeded => IpcError::custom("MAX_BALANCE_EXCEEDED", self.to_string()),
            Self::UnknownCurrency(_) => IpcError::custom("UNKNOWN_CURRENCY", self.to_string()),
            Self::BackendUnavailable(m) => IpcError::transport(m),
            Self::Storage(m) => IpcError::internal(m),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountData {
    pub initialized: bool,
    pub currency: String,
    pub balance: Money,
    pub frozen: bool,
    pub pay_enabled: bool,
    pub updated_at: u64,
}

impl Default for AccountData {
    fn default() -> Self {
        Self {
            initialized: false,
            currency: "coins".to_owned(),
            balance: Money::ZERO,
            frozen: false,
            pay_enabled: true,
            updated_at: 0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct BaltopSnapshot {
    entries: Vec<(ExaUuid, i64)>,
}

/// Состояние серверной казны (`treasury.bin`), аккумулирующей налоги с переводов, аукциона, ордеров и обменов.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TreasuryData {
    pub balance: Money,
    pub total_collected: Money,
    pub total_spent: Money,
    pub by_source: BTreeMap<String, Money>,
}

/// Балансы дополнительных валют игрока (`accounts_extra/<uuid>.bin`), хранятся отдельно от основной валюты.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExtraBalancesData {
    pub balances: HashMap<String, Money>,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditRecord {
    pub ts: u64,
    pub tx_id: u64,
    pub kind: String,
    pub from: Option<ExaUuid>,
    pub to: Option<ExaUuid>,
    pub amount: Money,
    pub fee: Money,
    pub currency: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferReceipt {
    pub tx_id: u64,
    pub gross: Money,
    pub net: Money,
    pub fee: Money,
    pub from_after: Money,
    pub to_after: Money,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BalanceMutationReceipt {
    pub tx_id: u64,
    pub new_balance: Money,
}

#[derive(Debug, Clone, Copy)]
pub struct LedgerStats {
    pub backend: &'static str,
    pub indexed_accounts: usize,
    pub total_supply_minor: i128,
    pub cached_shards: usize,
    pub audit_buffered: usize,
}

struct InFlightGuard<'a> {
    set: &'a Mutex<HashSet<ExaUuid>>,
    uuids: Vec<ExaUuid>,
}

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.set.lock().unwrap_or_else(PoisonError::into_inner);
        for u in &self.uuids {
            guard.remove(u);
        }
    }
}

#[derive(Default)]
struct IdempotencyCache {
    map: HashMap<String, (u64, Money)>,
    order: VecDeque<String>,
}

/// Унифицированный финансовый движок `ExaEconomy`:
/// по умолчанию использует встроенный краш-сейф `InternalLedger` (WAL + Sharded + RankedIndex),
/// либо опционально проксирует операции на внешний `PVault` через `pvault-ipc`.
pub struct EconomyLedger {
    config: Arc<JsonConfig<EconomyConfig>>,
    backend: LedgerBackend,
    treasury: Arc<DirtyStore<TreasuryData>>,
    extra_accounts: Arc<ShardedPlayerStore<ExtraBalancesData>>,
    audit: Arc<BufferedNdjsonLog<AuditRecord>>,
    #[cfg_attr(not(feature = "pvault"), allow(dead_code))]
    mailbox: OnceLock<Arc<MailboxService>>,
    next_local_tx: AtomicU64,
    in_flight: Mutex<HashSet<ExaUuid>>,
    idempotency: Mutex<IdempotencyCache>,
}

enum LedgerBackend {
    Internal(InternalLedger),
    #[cfg(feature = "pvault")]
    PVault,
    Unavailable(String),
}

struct InternalLedger {
    accounts: Arc<ShardedPlayerStore<AccountData>>,
    wal: Arc<AtomicTransferWal>,
    ranked: Arc<RankedIndex<ExaUuid>>,
    baltop_store: Arc<DirtyStore<BaltopSnapshot>>,
    baltop_dirty: Arc<AtomicBool>,
}

impl EconomyLedger {
    #[must_use]
    pub fn open(fs: Arc<PluginFs>, config: Arc<JsonConfig<EconomyConfig>>) -> Arc<Self> {
        let (backend_name, max_mb, max_archives, wal_compact) = config.read(|c| {
            (
                c.ledger.backend.trim().to_ascii_lowercase(),
                c.general.audit_max_size_mb.max(1),
                c.general.audit_max_archives,
                c.ledger.wal_compact_threshold.max(16),
            )
        });

        let rotation = LogRotation::MaxSize {
            file_name: "logs/transactions.ndjson".to_owned(),
            max_bytes: max_mb.saturating_mul(1024 * 1024),
            max_archives,
        };
        let audit = BufferedNdjsonLog::<AuditRecord>::new(Arc::clone(&fs), rotation, 512);

        let backend = match backend_name.as_str() {
            "" | "internal" => {
                let internal = InternalLedger::open(Arc::clone(&fs), &config, wal_compact);
                LedgerBackend::Internal(internal)
            }
            "pvault" => {
                #[cfg(feature = "pvault")]
                {
                    tracing::info!(plugin = "ExaEconomy", "ledger backend set to PVault IPC adapter");
                    LedgerBackend::PVault
                }
                #[cfg(not(feature = "pvault"))]
                {
                    tracing::error!(
                        plugin = "ExaEconomy",
                        "config requests ledger.backend = 'pvault', but binary was compiled without `--features pvault`; falling back to unavailable state"
                    );
                    LedgerBackend::Unavailable(
                        "ExaEconomy was compiled without `--features pvault`".to_owned(),
                    )
                }
            }
            other => {
                tracing::warn!(
                    plugin = "ExaEconomy",
                    backend = other,
                    "unknown ledger backend; defaulting to internal"
                );
                let internal = InternalLedger::open(Arc::clone(&fs), &config, wal_compact);
                LedgerBackend::Internal(internal)
            }
        };

        let treasury = DirtyStore::<TreasuryData>::load(
            Arc::clone(&fs),
            "treasury.bin",
            StorageFormat::Binary,
        );
        let extra_accounts = ShardedPlayerStore::<ExtraBalancesData>::load(
            Arc::clone(&fs),
            "accounts_extra",
            StorageFormat::Binary,
        );

        Arc::new(Self {
            config,
            backend,
            treasury,
            extra_accounts,
            audit,
            mailbox: OnceLock::new(),
            next_local_tx: AtomicU64::new(unix_timestamp_secs().saturating_mul(1000).max(1)),
            in_flight: Mutex::new(HashSet::new()),
            idempotency: Mutex::new(IdempotencyCache::default()),
        })
    }

    /// Привязывает `MailboxService` для безопасного фолбэка компенсационных возвратов (например, при сбое PVault IPC).
    pub fn attach_mailbox(&self, mailbox: Arc<MailboxService>) {
        let _ = self.mailbox.set(mailbox);
    }

    pub fn register_autosave(&self, app: &ExaApp<EconomyConfig>) {
        let (period, budget, idle_secs) = self.config.read(|c| {
            (
                c.ledger.autosave_period_ticks.max(20),
                c.ledger.autosave_max_files_per_tick.max(1),
                c.ledger.idle_evict_secs.max(60),
            )
        });

        app.track_log(&self.audit, Some(20 * 15));
        app.track_dirty(&self.treasury, Some(period));
        app.track_sharded(&self.extra_accounts, Some(period));

        if let LedgerBackend::Internal(ref internal) = self.backend {
            app.track_autosave(internal.accounts.start_autosave_with_options(
                period,
                period,
                budget,
                Some(Duration::from_secs(idle_secs)),
            ));
            let accs = Arc::clone(&internal.accounts);
            app.track_unload(move || accs.flush_on_unload());

            let ranked = Arc::clone(&internal.ranked);
            let baltop = Arc::clone(&internal.baltop_store);
            let dirty = Arc::clone(&internal.baltop_dirty);
            app.track_autosave(AutoSaveHandle::from_task_id(
                pumpkin_plugin_api::scheduler::schedule_repeating_task(
                    period,
                    period,
                    move |_server| {
                        let ranked = Arc::clone(&ranked);
                        let baltop = Arc::clone(&baltop);
                        let dirty = Arc::clone(&dirty);
                        async move {
                            if dirty.swap(false, Ordering::AcqRel) {
                                let snap = snapshot_ranked(&ranked);
                                baltop.mutate(|d| d.entries = snap);
                                if baltop.flush().is_err() {
                                    dirty.store(true, Ordering::Release);
                                }
                            }
                        }
                    },
                ),
            ));

            let ranked_unload = Arc::clone(&internal.ranked);
            let baltop_unload = Arc::clone(&internal.baltop_store);
            let dirty_unload = Arc::clone(&internal.baltop_dirty);
            app.track_unload(move || {
                if dirty_unload.swap(false, Ordering::AcqRel) {
                    let snap = snapshot_ranked(&ranked_unload);
                    baltop_unload.mutate(|d| d.entries = snap);
                    baltop_unload.flush_on_unload();
                }
            });
        }
    }

    #[must_use]
    pub fn backend_name(&self) -> &'static str {
        match self.backend {
            LedgerBackend::Internal(_) => "internal",
            #[cfg(feature = "pvault")]
            LedgerBackend::PVault => "pvault",
            LedgerBackend::Unavailable(_) => "unavailable",
        }
    }

    #[must_use]
    pub fn format_money(&self, amount: Money) -> String {
        self.config.read(|c| c.ledger.currency.format_amount(amount))
    }

    #[must_use]
    pub fn parse_money(&self, raw: &str) -> Option<Money> {
        self.config.read(|c| c.ledger.currency.parse_amount(raw))
    }

    #[must_use]
    pub fn currency_id(&self) -> String {
        self.config.read(|c| c.ledger.currency.id.clone())
    }

    #[must_use]
    pub fn resolve_currency(&self, requested: Option<&str>) -> Option<(String, CurrencyConfig, bool)> {
        self.config.read(|c| c.ledger.find_currency(requested))
    }

    #[must_use]
    pub fn list_currencies(&self) -> Vec<(String, CurrencyConfig, bool)> {
        self.config.read(|c| c.ledger.list_currencies())
    }

    #[must_use]
    pub fn format_currency(&self, currency: Option<&str>, amount: Money) -> String {
        self.config.read(|c| match c.ledger.find_currency(currency) {
            Some((_, cfg, _)) => cfg.format_amount(amount),
            None => c.ledger.currency.format_amount(amount),
        })
    }

    // =========================================================================
    // Серверная казна (Treasury)
    // =========================================================================

    /// Зачисляет долю налога (`treasury_tax_share_percent`) в серверную казну с разбивкой по источнику.
    pub fn collect_tax(&self, source: &str, fee: Money) {
        if !fee.is_positive() {
            return;
        }
        let (enabled, share_pct) = self
            .config
            .read(|c| (c.ledger.treasury_enabled, c.ledger.treasury_tax_share_percent));
        if !enabled {
            return;
        }
        let share_bps = percent_to_bps(share_pct);
        if share_bps == 0 {
            return;
        }
        let share = if share_bps >= 10_000 {
            fee
        } else {
            fee.checked_split_fee(share_bps).map_or(Money::ZERO, |(_, part)| part)
        };
        if !share.is_positive() {
            return;
        }
        let src = source.to_owned();
        self.treasury.mutate(|t| {
            t.balance = t.balance.saturating_add(share);
            t.total_collected = t.total_collected.saturating_add(share);
            let entry = t.by_source.entry(src).or_insert(Money::ZERO);
            *entry = entry.saturating_add(share);
        });
    }

    #[must_use]
    pub fn treasury_snapshot(&self) -> TreasuryData {
        self.treasury.read(Clone::clone)
    }

    pub fn treasury_deposit(
        &self,
        amount: Money,
        reason: impl Into<String>,
    ) -> Result<Money, LedgerError> {
        if !amount.is_positive() {
            return Err(LedgerError::InvalidAmount);
        }
        let next = self.treasury.mutate(|t| {
            t.balance = t.balance.saturating_add(amount);
            t.balance
        });
        let _ = self.treasury.flush();
        let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);
        self.record_audit(
            tx_id,
            "treasury_deposit",
            None,
            None,
            amount,
            Money::ZERO,
            reason.into(),
        );
        Ok(next)
    }

    pub fn treasury_withdraw(
        &self,
        amount: Money,
        reason: impl Into<String>,
    ) -> Result<Money, LedgerError> {
        if !amount.is_positive() {
            return Err(LedgerError::InvalidAmount);
        }
        let res = self.treasury.mutate_if(|t| {
            if t.balance < amount {
                return (
                    Err(LedgerError::InsufficientFunds {
                        have: t.balance,
                        need: amount,
                    }),
                    false,
                );
            }
            let Some(next) = t.balance.checked_sub(amount) else {
                return (Err(LedgerError::InvalidAmount), false);
            };
            t.balance = next;
            t.total_spent = t.total_spent.saturating_add(amount);
            (Ok(next), true)
        })?;
        let _ = self.treasury.flush();
        let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);
        self.record_audit(
            tx_id,
            "treasury_withdraw",
            None,
            None,
            amount,
            Money::ZERO,
            reason.into(),
        );
        Ok(res)
    }

    fn acquire_in_flight(&self, uuids: &[ExaUuid]) -> Result<InFlightGuard<'_>, LedgerError> {
        let mut unique: Vec<ExaUuid> = Vec::with_capacity(uuids.len());
        for &u in uuids {
            if !unique.contains(&u) {
                unique.push(u);
            }
        }
        let mut guard = self.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
        for &u in &unique {
            if guard.contains(&u) {
                return Err(LedgerError::Busy);
            }
        }
        for &u in &unique {
            guard.insert(u);
        }
        Ok(InFlightGuard {
            set: &self.in_flight,
            uuids: unique,
        })
    }

    fn check_idempotency(&self, key: Option<&str>) -> Option<BalanceMutationReceipt> {
        let k = key?.trim();
        if k.is_empty() {
            return None;
        }
        let cache = self.idempotency.lock().unwrap_or_else(PoisonError::into_inner);
        cache.map.get(k).map(|&(tx_id, new_balance)| BalanceMutationReceipt {
            tx_id,
            new_balance,
        })
    }

    fn remember_idempotency(&self, key: Option<&str>, receipt: BalanceMutationReceipt) {
        let Some(k) = key.map(str::trim).filter(|s| !s.is_empty()) else {
            return;
        };
        let mut cache = self.idempotency.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = cache.map.get_mut(k) {
            *entry = (receipt.tx_id, receipt.new_balance);
            return;
        }
        while cache.map.len() >= MAX_IDEMPOTENCY_ENTRIES {
            if let Some(oldest) = cache.order.pop_front() {
                cache.map.remove(&oldest);
            } else {
                cache.map.clear();
                break;
            }
        }
        let owned = k.to_owned();
        cache.order.push_back(owned.clone());
        cache.map.insert(owned, (receipt.tx_id, receipt.new_balance));
    }

    #[allow(clippy::too_many_arguments)]
    fn record_audit(
        &self,
        tx_id: u64,
        kind: &str,
        from: Option<ExaUuid>,
        to: Option<ExaUuid>,
        amount: Money,
        fee: Money,
        reason: String,
    ) {
        self.record_audit_currency(tx_id, kind, from, to, amount, fee, self.currency_id(), reason);
    }

    #[allow(clippy::too_many_arguments)]
    fn record_audit_currency(
        &self,
        tx_id: u64,
        kind: &str,
        from: Option<ExaUuid>,
        to: Option<ExaUuid>,
        amount: Money,
        fee: Money,
        currency: String,
        reason: String,
    ) {
        if !self.config.read(|c| c.general.audit_log_enabled) {
            return;
        }
        self.audit.push(AuditRecord {
            ts: unix_timestamp_secs(),
            tx_id,
            kind: kind.to_owned(),
            from,
            to,
            amount,
            fee,
            currency,
            reason,
        });
    }

    pub async fn balance(&self, uuid: ExaUuid) -> Result<Money, LedgerError> {
        match &self.backend {
            LedgerBackend::Internal(internal) => Ok(internal.ensure_account(uuid, &self.config)?.balance),
            #[cfg(feature = "pvault")]
            LedgerBackend::PVault => {
                let wallet = pvault_ipc::account::player(&uuid.to_wit());
                let raw = pvault_ipc::Economy::balance(&wallet)
                    .await
                    .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;
                Ok(pvault_raw_to_money(raw))
            }
            LedgerBackend::Unavailable(msg) => Err(LedgerError::BackendUnavailable(msg.clone())),
        }
    }

    pub async fn has(&self, uuid: ExaUuid, amount: Money) -> Result<bool, LedgerError> {
        if amount.is_negative() {
            return Err(LedgerError::InvalidAmount);
        }
        if amount.is_zero() {
            return Ok(true);
        }
        Ok(self.balance(uuid).await? >= amount)
    }

    pub fn is_frozen(&self, uuid: ExaUuid) -> bool {
        match &self.backend {
            LedgerBackend::Internal(internal) => internal
                .ensure_account(uuid, &self.config)
                .map(|a| a.frozen)
                .unwrap_or(false),
            _ => false,
        }
    }

    pub fn set_frozen(&self, uuid: ExaUuid, frozen: bool) -> Result<(), LedgerError> {
        match &self.backend {
            LedgerBackend::Internal(internal) => {
                let (starting, cur) = self
                    .config
                    .read(|c| (c.ledger.currency.starting_money(), c.ledger.currency.id.clone()));
                internal
                    .accounts
                    .mutate(uuid, |acc| {
                        init_if_needed(acc, starting, &cur);
                        acc.frozen = frozen;
                        acc.updated_at = unix_timestamp_secs();
                    })
                    .map_err(|e| LedgerError::Storage(e.to_string()))?;
                let _ = internal.accounts.flush_player(uuid);
                Ok(())
            }
            _ => Err(LedgerError::BackendUnavailable(
                "account freezing requires internal backend".to_owned(),
            )),
        }
    }

    #[allow(dead_code)]
    pub fn pay_enabled(&self, uuid: ExaUuid) -> bool {
        match &self.backend {
            LedgerBackend::Internal(internal) => internal
                .ensure_account(uuid, &self.config)
                .map(|a| a.pay_enabled)
                .unwrap_or(true),
            _ => true,
        }
    }

    pub fn toggle_pay(&self, uuid: ExaUuid) -> Result<bool, LedgerError> {
        match &self.backend {
            LedgerBackend::Internal(internal) => {
                let (starting, cur) = self
                    .config
                    .read(|c| (c.ledger.currency.starting_money(), c.ledger.currency.id.clone()));
                let next = internal
                    .accounts
                    .mutate(uuid, |acc| {
                        init_if_needed(acc, starting, &cur);
                        acc.pay_enabled = !acc.pay_enabled;
                        acc.updated_at = unix_timestamp_secs();
                        acc.pay_enabled
                    })
                    .map_err(|e| LedgerError::Storage(e.to_string()))?;
                Ok(next)
            }
            _ => Ok(true),
        }
    }

    pub async fn deposit(
        &self,
        uuid: ExaUuid,
        amount: Money,
        reason: impl Into<String>,
        idempotency_key: Option<&str>,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        self.deposit_inner(uuid, amount, reason, idempotency_key, false)
            .await
    }

    /// Админ-начисление валюты, допускающее изменение даже замороженного счёта.
    pub async fn deposit_admin(
        &self,
        uuid: ExaUuid,
        amount: Money,
        reason: impl Into<String>,
        idempotency_key: Option<&str>,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        self.deposit_inner(uuid, amount, reason, idempotency_key, true)
            .await
    }

    async fn deposit_inner(
        &self,
        uuid: ExaUuid,
        amount: Money,
        reason: impl Into<String>,
        idempotency_key: Option<&str>,
        bypass_freeze: bool,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        if !amount.is_positive() {
            return Err(LedgerError::InvalidAmount);
        }
        if let Some(cached) = self.check_idempotency(idempotency_key) {
            return Ok(cached);
        }
        let reason = reason.into();
        let _guard = self.acquire_in_flight(&[uuid])?;
        let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);

        let new_balance = match &self.backend {
            LedgerBackend::Internal(internal) => {
                let (starting, max_bal, cur) = self.config.read(|c| {
                    (
                        c.ledger.currency.starting_money(),
                        c.ledger.currency.max_money(),
                        c.ledger.currency.id.clone(),
                    )
                });
                let res = internal
                    .accounts
                    .mutate_if(uuid, |acc| {
                        init_if_needed(acc, starting, &cur);
                        if acc.frozen && !bypass_freeze {
                            return (Err(LedgerError::AccountFrozen), false);
                        }
                        let Some(next) = acc.balance.checked_add(amount) else {
                            return (Err(LedgerError::MaxBalanceExceeded), false);
                        };
                        if next > max_bal {
                            return (Err(LedgerError::MaxBalanceExceeded), false);
                        }
                        acc.balance = next;
                        acc.updated_at = unix_timestamp_secs();
                        (Ok(next), true)
                    })
                    .map_err(|e| LedgerError::Storage(e.to_string()))??;
                internal.upsert_ranked(uuid, res);
                res
            }
            #[cfg(feature = "pvault")]
            LedgerBackend::PVault => {
                let wallet = pvault_ipc::account::player(&uuid.to_wit());
                pvault_ipc::Economy::deposit(&wallet, amount.minor() as u64, &reason)
                    .await
                    .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;
                let raw = pvault_ipc::Economy::balance(&wallet)
                    .await
                    .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;
                pvault_raw_to_money(raw)
            }
            LedgerBackend::Unavailable(msg) => {
                return Err(LedgerError::BackendUnavailable(msg.clone()));
            }
        };

        let receipt = BalanceMutationReceipt { tx_id, new_balance };
        self.remember_idempotency(idempotency_key, receipt);
        self.record_audit(tx_id, "deposit", None, Some(uuid), amount, Money::ZERO, reason);
        Ok(receipt)
    }

    pub async fn withdraw(
        &self,
        uuid: ExaUuid,
        amount: Money,
        reason: impl Into<String>,
        idempotency_key: Option<&str>,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        self.withdraw_inner(uuid, amount, reason, idempotency_key, false)
            .await
    }

    /// Админ-списание валюты, допускающее конфискацию средств даже с замороженного счёта.
    pub async fn withdraw_admin(
        &self,
        uuid: ExaUuid,
        amount: Money,
        reason: impl Into<String>,
        idempotency_key: Option<&str>,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        self.withdraw_inner(uuid, amount, reason, idempotency_key, true)
            .await
    }

    async fn withdraw_inner(
        &self,
        uuid: ExaUuid,
        amount: Money,
        reason: impl Into<String>,
        idempotency_key: Option<&str>,
        bypass_freeze: bool,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        if !amount.is_positive() {
            return Err(LedgerError::InvalidAmount);
        }
        if let Some(cached) = self.check_idempotency(idempotency_key) {
            return Ok(cached);
        }
        let reason = reason.into();
        let _guard = self.acquire_in_flight(&[uuid])?;
        let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);

        let new_balance = match &self.backend {
            LedgerBackend::Internal(internal) => {
                let (starting, cur) = self
                    .config
                    .read(|c| (c.ledger.currency.starting_money(), c.ledger.currency.id.clone()));
                let res = internal
                    .accounts
                    .mutate_if(uuid, |acc| {
                        init_if_needed(acc, starting, &cur);
                        if acc.frozen && !bypass_freeze {
                            return (Err(LedgerError::AccountFrozen), false);
                        }
                        if acc.balance < amount {
                            return (
                                Err(LedgerError::InsufficientFunds {
                                    have: acc.balance,
                                    need: amount,
                                }),
                                false,
                            );
                        }
                        let Some(next) = acc.balance.checked_sub(amount) else {
                            return (Err(LedgerError::InvalidAmount), false);
                        };
                        acc.balance = next;
                        acc.updated_at = unix_timestamp_secs();
                        (Ok(next), true)
                    })
                    .map_err(|e| LedgerError::Storage(e.to_string()))??;
                internal.upsert_ranked(uuid, res);
                res
            }
            #[cfg(feature = "pvault")]
            LedgerBackend::PVault => {
                let wallet = pvault_ipc::account::player(&uuid.to_wit());
                let have_raw = pvault_ipc::Economy::balance(&wallet)
                    .await
                    .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;
                let have = pvault_raw_to_money(have_raw);
                if have < amount {
                    return Err(LedgerError::InsufficientFunds { have, need: amount });
                }
                pvault_ipc::Economy::withdraw(&wallet, amount.minor() as u64, &reason)
                    .await
                    .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;
                let after = pvault_ipc::Economy::balance(&wallet)
                    .await
                    .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;
                pvault_raw_to_money(after)
            }
            LedgerBackend::Unavailable(msg) => {
                return Err(LedgerError::BackendUnavailable(msg.clone()));
            }
        };

        let receipt = BalanceMutationReceipt { tx_id, new_balance };
        self.remember_idempotency(idempotency_key, receipt);
        self.record_audit(tx_id, "withdraw", Some(uuid), None, amount, Money::ZERO, reason);
        Ok(receipt)
    }

    pub async fn set_balance(
        &self,
        uuid: ExaUuid,
        target: Money,
        reason: impl Into<String>,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        if target.is_negative() {
            return Err(LedgerError::InvalidAmount);
        }
        let max_bal = self.config.read(|c| c.ledger.currency.max_money());
        if target > max_bal {
            return Err(LedgerError::MaxBalanceExceeded);
        }
        let reason = reason.into();
        let _guard = self.acquire_in_flight(&[uuid])?;
        let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);

        match &self.backend {
            LedgerBackend::Internal(internal) => {
                let cur = self.currency_id();
                internal
                    .accounts
                    .mutate(uuid, |acc| {
                        acc.initialized = true;
                        acc.currency = cur;
                        acc.balance = target;
                        acc.updated_at = unix_timestamp_secs();
                    })
                    .map_err(|e| LedgerError::Storage(e.to_string()))?;
                internal.upsert_ranked(uuid, target);
                let _ = internal.accounts.flush_player(uuid);
            }
            #[cfg(feature = "pvault")]
            LedgerBackend::PVault => {
                let current = self.balance(uuid).await?;
                let wallet = pvault_ipc::account::player(&uuid.to_wit());
                if target > current {
                    let diff = target.checked_sub(current).ok_or(LedgerError::InvalidAmount)?;
                    pvault_ipc::Economy::deposit(&wallet, diff.minor() as u64, &reason)
                        .await
                        .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;
                } else if target < current {
                    let diff = current.checked_sub(target).ok_or(LedgerError::InvalidAmount)?;
                    pvault_ipc::Economy::withdraw(&wallet, diff.minor() as u64, &reason)
                        .await
                        .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;
                }
            }
            LedgerBackend::Unavailable(msg) => {
                return Err(LedgerError::BackendUnavailable(msg.clone()));
            }
        }

        self.record_audit(tx_id, "set", None, Some(uuid), target, Money::ZERO, reason);
        Ok(BalanceMutationReceipt {
            tx_id,
            new_balance: target,
        })
    }

    /// Атомарный перевод `gross` от `from` к `to` с налогом `fee_percent` (через `AtomicTransferWal` в internal-режиме).
    pub async fn transfer_with_fee(
        &self,
        from: ExaUuid,
        to: ExaUuid,
        gross: Money,
        fee_percent: f64,
        check_pay_toggle: bool,
        reason: impl Into<String>,
    ) -> Result<TransferReceipt, LedgerError> {
        if from == to {
            return Err(LedgerError::SameAccount);
        }
        if !gross.is_positive() {
            return Err(LedgerError::InvalidAmount);
        }
        let fee_bps = percent_to_bps(fee_percent);
        let (net, fee) = gross
            .checked_split_fee(fee_bps)
            .ok_or(LedgerError::InvalidAmount)?;
        let reason = reason.into();
        let _guard = self.acquire_in_flight(&[from, to])?;

        match &self.backend {
            LedgerBackend::Internal(internal) => {
                let from_acc = internal.ensure_account(from, &self.config)?;
                let to_acc = internal.ensure_account(to, &self.config)?;
                if from_acc.frozen || to_acc.frozen {
                    return Err(LedgerError::AccountFrozen);
                }
                if check_pay_toggle && !to_acc.pay_enabled {
                    return Err(LedgerError::PayDisabled);
                }
                if from_acc.balance < gross {
                    return Err(LedgerError::InsufficientFunds {
                        have: from_acc.balance,
                        need: gross,
                    });
                }
                let max_bal = self.config.read(|c| c.ledger.currency.max_money());
                let from_after = from_acc
                    .balance
                    .checked_sub(gross)
                    .ok_or(LedgerError::InvalidAmount)?;
                let to_after = to_acc
                    .balance
                    .checked_add(net)
                    .ok_or(LedgerError::MaxBalanceExceeded)?;
                if to_after > max_bal {
                    return Err(LedgerError::MaxBalanceExceeded);
                }

                // 1. WAL Begin (CRC32)
                let tx_id = internal
                    .wal
                    .begin(from, to, net, fee, from_after, to_after, reason.clone())
                    .map_err(|e| LedgerError::Storage(e.to_string()))?;

                let now = unix_timestamp_secs();
                let mut from_mutated = false;
                let mut to_mutated = false;
                let mut from_flushed = false;

                let apply_res = (|| -> ExaResult<()> {
                    internal.accounts.mutate(from, |a| {
                        a.balance = from_after;
                        a.updated_at = now;
                    })?;
                    from_mutated = true;
                    internal.accounts.mutate(to, |a| {
                        a.balance = to_after;
                        a.updated_at = now;
                    })?;
                    to_mutated = true;
                    internal.accounts.flush_player(from)?;
                    from_flushed = true;
                    internal.accounts.flush_player(to)?;
                    Ok(())
                })();

                if let Err(err) = apply_res {
                    // Полный откат памяти и диска, чтобы не оставлять рассинхрон между счетами.
                    if from_mutated {
                        let _ = internal.accounts.mutate(from, |a| {
                            a.balance = from_acc.balance;
                            a.updated_at = from_acc.updated_at;
                        });
                    }
                    if to_mutated {
                        let _ = internal.accounts.mutate(to, |a| {
                            a.balance = to_acc.balance;
                            a.updated_at = to_acc.updated_at;
                        });
                    }
                    let disk_reverted = if from_flushed {
                        internal.accounts.flush_player(from).is_ok()
                    } else {
                        true
                    };
                    if disk_reverted {
                        let _ = internal.wal.abort(tx_id);
                    } else {
                        // Не абортим WAL, если диск отправителя не удалось откатить —
                        // при рестарте WAL восстановит консистентное состояние.
                        tracing::error!(
                            plugin = "ExaEconomy",
                            tx_id,
                            from = %from,
                            to = %to,
                            "transfer rollback flush failed; preserving WAL entry for crash recovery"
                        );
                    }
                    return Err(LedgerError::Storage(err.to_string()));
                }

                // 2. WAL Commit + RankedIndex update + Treasury tax
                let _ = internal.wal.commit(tx_id);
                internal.upsert_ranked(from, from_after);
                internal.upsert_ranked(to, to_after);
                if fee.is_positive() {
                    let src = if reason.starts_with("trade") {
                        "trade"
                    } else {
                        "pay"
                    };
                    self.collect_tax(src, fee);
                }

                self.record_audit(tx_id, "transfer", Some(from), Some(to), gross, fee, reason);
                Ok(TransferReceipt {
                    tx_id,
                    gross,
                    net,
                    fee,
                    from_after,
                    to_after,
                })
            }
            #[cfg(feature = "pvault")]
            LedgerBackend::PVault => {
                let from_wallet = pvault_ipc::account::player(&from.to_wit());
                let to_wallet = pvault_ipc::account::player(&to.to_wit());
                let have_raw = pvault_ipc::Economy::balance(&from_wallet)
                    .await
                    .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;
                let have = pvault_raw_to_money(have_raw);
                if have < gross {
                    return Err(LedgerError::InsufficientFunds { have, need: gross });
                }

                pvault_ipc::Economy::withdraw(&from_wallet, gross.minor() as u64, &reason)
                    .await
                    .map_err(|e| LedgerError::BackendUnavailable(format!("{e:?}")))?;

                if net.is_positive()
                    && let Err(dep_err) =
                        pvault_ipc::Economy::deposit(&to_wallet, net.minor() as u64, &reason).await
                {
                    // Немедленный компенсационный возврат плательщику при сбое IPC!
                    let refund_reason = format!("compensation refund: {reason}");
                    if let Err(ref_err) =
                        pvault_ipc::Economy::deposit(&from_wallet, gross.minor() as u64, &refund_reason)
                            .await
                    {
                        tracing::error!(
                            plugin = "ExaEconomy",
                            from = %from,
                            amount = gross.minor(),
                            error = ?ref_err,
                            "CRITICAL: PVault compensation refund failed; routing funds to mailbox"
                        );
                        if let Some(mb) = self.mailbox.get() {
                            let _ = mb.deliver_currency(
                                from,
                                gross,
                                self.currency_id(),
                                MailSource::FailedRefund,
                                format!("PVault refund fallback: {reason}"),
                            );
                        }
                    }
                    return Err(LedgerError::BackendUnavailable(format!("{dep_err:?}")));
                }

                let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);
                let from_after = pvault_ipc::Economy::balance(&from_wallet)
                    .await
                    .map(pvault_raw_to_money)
                    .unwrap_or_else(|_| have.saturating_sub(gross));
                let to_after = pvault_ipc::Economy::balance(&to_wallet)
                    .await
                    .map(pvault_raw_to_money)
                    .unwrap_or(Money::ZERO);

                if fee.is_positive() {
                    let src = if reason.starts_with("trade") {
                        "trade"
                    } else {
                        "pay"
                    };
                    self.collect_tax(src, fee);
                }
                self.record_audit(tx_id, "transfer", Some(from), Some(to), gross, fee, reason);
                Ok(TransferReceipt {
                    tx_id,
                    gross,
                    net,
                    fee,
                    from_after,
                    to_after,
                })
            }
            LedgerBackend::Unavailable(msg) => Err(LedgerError::BackendUnavailable(msg.clone())),
        }
    }

    // =========================================================================
    // Мультивалютные операции (прозрачный диспетчер primary / extra_currencies)
    // =========================================================================

    fn resolve_currency_or_err(
        &self,
        currency: Option<&str>,
    ) -> Result<(String, CurrencyConfig, bool), LedgerError> {
        self.resolve_currency(currency).ok_or_else(|| {
            LedgerError::UnknownCurrency(currency.unwrap_or("").trim().to_owned())
        })
    }

    pub async fn balance_currency(
        &self,
        uuid: ExaUuid,
        currency: Option<&str>,
    ) -> Result<Money, LedgerError> {
        let (cur_id, cur_cfg, is_primary) = self.resolve_currency_or_err(currency)?;
        if is_primary {
            return self.balance(uuid).await;
        }
        let starting = cur_cfg.starting_money();
        let data = self
            .extra_accounts
            .get_or_load(uuid)
            .map_err(|e| LedgerError::Storage(e.to_string()))?;
        Ok(data.balances.get(&cur_id).copied().unwrap_or(starting))
    }

    pub async fn has_currency(
        &self,
        uuid: ExaUuid,
        currency: Option<&str>,
        amount: Money,
    ) -> Result<bool, LedgerError> {
        if amount.is_negative() {
            return Err(LedgerError::InvalidAmount);
        }
        if amount.is_zero() {
            return Ok(true);
        }
        Ok(self.balance_currency(uuid, currency).await? >= amount)
    }

    pub async fn deposit_currency(
        &self,
        uuid: ExaUuid,
        currency: Option<&str>,
        amount: Money,
        reason: impl Into<String>,
        idempotency_key: Option<&str>,
        bypass_freeze: bool,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        let (cur_id, cur_cfg, is_primary) = self.resolve_currency_or_err(currency)?;
        if is_primary {
            return self
                .deposit_inner(uuid, amount, reason, idempotency_key, bypass_freeze)
                .await;
        }
        if !amount.is_positive() {
            return Err(LedgerError::InvalidAmount);
        }
        if let Some(cached) = self.check_idempotency(idempotency_key) {
            return Ok(cached);
        }
        if !bypass_freeze && self.is_frozen(uuid) {
            return Err(LedgerError::AccountFrozen);
        }
        let reason = reason.into();
        let _guard = self.acquire_in_flight(&[uuid])?;
        let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);
        let starting = cur_cfg.starting_money();
        let max_bal = cur_cfg.max_money();

        let new_balance = self
            .extra_accounts
            .mutate_if(uuid, |extra| {
                let cur_bal = extra.balances.get(&cur_id).copied().unwrap_or(starting);
                let Some(next) = cur_bal.checked_add(amount) else {
                    return (Err(LedgerError::MaxBalanceExceeded), false);
                };
                if next > max_bal {
                    return (Err(LedgerError::MaxBalanceExceeded), false);
                }
                extra.balances.insert(cur_id.clone(), next);
                extra.updated_at = unix_timestamp_secs();
                (Ok(next), true)
            })
            .map_err(|e| LedgerError::Storage(e.to_string()))??;

        let receipt = BalanceMutationReceipt { tx_id, new_balance };
        self.remember_idempotency(idempotency_key, receipt);
        self.record_audit_currency(
            tx_id,
            "deposit",
            None,
            Some(uuid),
            amount,
            Money::ZERO,
            cur_id,
            reason,
        );
        Ok(receipt)
    }

    pub async fn withdraw_currency(
        &self,
        uuid: ExaUuid,
        currency: Option<&str>,
        amount: Money,
        reason: impl Into<String>,
        idempotency_key: Option<&str>,
        bypass_freeze: bool,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        let (cur_id, cur_cfg, is_primary) = self.resolve_currency_or_err(currency)?;
        if is_primary {
            return self
                .withdraw_inner(uuid, amount, reason, idempotency_key, bypass_freeze)
                .await;
        }
        if !amount.is_positive() {
            return Err(LedgerError::InvalidAmount);
        }
        if let Some(cached) = self.check_idempotency(idempotency_key) {
            return Ok(cached);
        }
        if !bypass_freeze && self.is_frozen(uuid) {
            return Err(LedgerError::AccountFrozen);
        }
        let reason = reason.into();
        let _guard = self.acquire_in_flight(&[uuid])?;
        let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);
        let starting = cur_cfg.starting_money();

        let new_balance = self
            .extra_accounts
            .mutate_if(uuid, |extra| {
                let cur_bal = extra.balances.get(&cur_id).copied().unwrap_or(starting);
                if cur_bal < amount {
                    return (
                        Err(LedgerError::InsufficientFunds {
                            have: cur_bal,
                            need: amount,
                        }),
                        false,
                    );
                }
                let Some(next) = cur_bal.checked_sub(amount) else {
                    return (Err(LedgerError::InvalidAmount), false);
                };
                extra.balances.insert(cur_id.clone(), next);
                extra.updated_at = unix_timestamp_secs();
                (Ok(next), true)
            })
            .map_err(|e| LedgerError::Storage(e.to_string()))??;

        let receipt = BalanceMutationReceipt { tx_id, new_balance };
        self.remember_idempotency(idempotency_key, receipt);
        self.record_audit_currency(
            tx_id,
            "withdraw",
            Some(uuid),
            None,
            amount,
            Money::ZERO,
            cur_id,
            reason,
        );
        Ok(receipt)
    }

    pub async fn set_balance_currency(
        &self,
        uuid: ExaUuid,
        currency: Option<&str>,
        target: Money,
        reason: impl Into<String>,
    ) -> Result<BalanceMutationReceipt, LedgerError> {
        let (cur_id, cur_cfg, is_primary) = self.resolve_currency_or_err(currency)?;
        if is_primary {
            return self.set_balance(uuid, target, reason).await;
        }
        if target.is_negative() {
            return Err(LedgerError::InvalidAmount);
        }
        if target > cur_cfg.max_money() {
            return Err(LedgerError::MaxBalanceExceeded);
        }
        let reason = reason.into();
        let _guard = self.acquire_in_flight(&[uuid])?;
        let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);
        self.extra_accounts
            .mutate(uuid, |extra| {
                extra.balances.insert(cur_id.clone(), target);
                extra.updated_at = unix_timestamp_secs();
            })
            .map_err(|e| LedgerError::Storage(e.to_string()))?;
        let _ = self.extra_accounts.flush_player(uuid);

        self.record_audit_currency(
            tx_id,
            "set",
            None,
            Some(uuid),
            target,
            Money::ZERO,
            cur_id,
            reason,
        );
        Ok(BalanceMutationReceipt {
            tx_id,
            new_balance: target,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn transfer_currency(
        &self,
        from: ExaUuid,
        to: ExaUuid,
        currency: Option<&str>,
        gross: Money,
        fee_percent: f64,
        check_pay_toggle: bool,
        reason: impl Into<String>,
    ) -> Result<TransferReceipt, LedgerError> {
        let (cur_id, cur_cfg, is_primary) = self.resolve_currency_or_err(currency)?;
        if is_primary {
            return self
                .transfer_with_fee(from, to, gross, fee_percent, check_pay_toggle, reason)
                .await;
        }
        if from == to {
            return Err(LedgerError::SameAccount);
        }
        if !gross.is_positive() {
            return Err(LedgerError::InvalidAmount);
        }
        if self.is_frozen(from) || self.is_frozen(to) {
            return Err(LedgerError::AccountFrozen);
        }
        if check_pay_toggle && !self.pay_enabled(to) {
            return Err(LedgerError::PayDisabled);
        }
        let fee_bps = percent_to_bps(fee_percent);
        let (net, fee) = gross
            .checked_split_fee(fee_bps)
            .ok_or(LedgerError::InvalidAmount)?;
        let reason = reason.into();
        let _guard = self.acquire_in_flight(&[from, to])?;

        let starting = cur_cfg.starting_money();
        let max_bal = cur_cfg.max_money();
        let from_data = self
            .extra_accounts
            .get_or_load(from)
            .map_err(|e| LedgerError::Storage(e.to_string()))?;
        let to_data = self
            .extra_accounts
            .get_or_load(to)
            .map_err(|e| LedgerError::Storage(e.to_string()))?;
        let from_before = from_data.balances.get(&cur_id).copied().unwrap_or(starting);
        let to_before = to_data.balances.get(&cur_id).copied().unwrap_or(starting);
        if from_before < gross {
            return Err(LedgerError::InsufficientFunds {
                have: from_before,
                need: gross,
            });
        }
        let from_after = from_before
            .checked_sub(gross)
            .ok_or(LedgerError::InvalidAmount)?;
        let to_after = to_before
            .checked_add(net)
            .ok_or(LedgerError::MaxBalanceExceeded)?;
        if to_after > max_bal {
            return Err(LedgerError::MaxBalanceExceeded);
        }

        let now = unix_timestamp_secs();
        self.extra_accounts
            .mutate(from, |e| {
                e.balances.insert(cur_id.clone(), from_after);
                e.updated_at = now;
            })
            .map_err(|e| LedgerError::Storage(e.to_string()))?;
        if let Err(err) = self.extra_accounts.mutate(to, |e| {
            e.balances.insert(cur_id.clone(), to_after);
            e.updated_at = now;
        }) {
            let _ = self.extra_accounts.mutate(from, |e| {
                e.balances.insert(cur_id.clone(), from_before);
                e.updated_at = now;
            });
            return Err(LedgerError::Storage(err.to_string()));
        }
        let _ = self.extra_accounts.flush_player(from);
        let _ = self.extra_accounts.flush_player(to);

        let tx_id = self.next_local_tx.fetch_add(1, Ordering::SeqCst);
        self.record_audit_currency(
            tx_id,
            "transfer",
            Some(from),
            Some(to),
            gross,
            fee,
            cur_id,
            reason,
        );
        Ok(TransferReceipt {
            tx_id,
            gross,
            net,
            fee,
            from_after,
            to_after,
        })
    }

    /// Возвращает страницу топа богатейших игроков (0-based `page`) и общее число счетов.
    #[must_use]
    pub fn top_page(&self, page: usize, per_page: usize) -> (Vec<(ExaUuid, Money)>, usize) {
        match &self.backend {
            LedgerBackend::Internal(internal) => {
                let (rows, total) = internal.ranked.top_page(page, per_page);
                let mapped = rows.into_iter().map(|(u, m)| (u, Money::from_minor(m))).collect();
                (mapped, total)
            }
            _ => (Vec::new(), 0),
        }
    }

    #[must_use]
    pub fn rank_of(&self, uuid: ExaUuid) -> Option<(usize, Money)> {
        match &self.backend {
            LedgerBackend::Internal(internal) => internal
                .ranked
                .rank_of(uuid)
                .map(|(rank, minor)| (rank, Money::from_minor(minor))),
            _ => None,
        }
    }

    #[must_use]
    pub fn total_supply(&self) -> i128 {
        match &self.backend {
            LedgerBackend::Internal(internal) => internal.ranked.total_supply(),
            _ => 0,
        }
    }

    pub fn recent_history(&self, target: ExaUuid, limit: usize) -> Vec<AuditRecord> {
        self.audit
            .query_filtered(0, limit, |rec| rec.from == Some(target) || rec.to == Some(target))
            .unwrap_or_default()
    }

    pub fn rebuild_baltop_index(&self) -> Result<usize, LedgerError> {
        let LedgerBackend::Internal(ref internal) = self.backend else {
            return Err(LedgerError::BackendUnavailable(
                "baltop index is only available with internal backend".to_owned(),
            ));
        };
        let uuids = internal
            .accounts
            .list_persisted_uuids()
            .map_err(|e| LedgerError::Storage(e.to_string()))?;
        internal.ranked.clear();
        let mut entries = Vec::with_capacity(uuids.len());
        for uuid in uuids {
            if let Ok(acc) = internal.accounts.get_or_load(uuid)
                && acc.initialized
            {
                internal.ranked.upsert_money(uuid, acc.balance);
                entries.push((uuid, acc.balance.minor()));
            }
        }
        let count = entries.len();
        internal.baltop_store.mutate(|d| d.entries = entries);
        let _ = internal.baltop_store.flush();
        internal.baltop_dirty.store(false, Ordering::Release);
        Ok(count)
    }

    pub fn flush_all(&self) -> Result<(), LedgerError> {
        let _ = self.audit.flush();
        let _ = self.treasury.flush();
        let _ = self.extra_accounts.flush_dirty();
        if let LedgerBackend::Internal(ref internal) = self.backend {
            internal
                .accounts
                .flush_dirty()
                .map_err(|e| LedgerError::Storage(e.to_string()))?;
            if internal.baltop_dirty.swap(false, Ordering::AcqRel) {
                let snap = snapshot_ranked(&internal.ranked);
                internal.baltop_store.mutate(|d| d.entries = snap);
                if internal.baltop_store.flush().is_err() {
                    internal.baltop_dirty.store(true, Ordering::Release);
                }
            }
        }
        Ok(())
    }

    #[must_use]
    pub fn stats(&self) -> LedgerStats {
        match &self.backend {
            LedgerBackend::Internal(internal) => LedgerStats {
                backend: "internal",
                indexed_accounts: internal.ranked.len(),
                total_supply_minor: internal.ranked.total_supply(),
                cached_shards: internal.accounts.cached_len(),
                audit_buffered: self.audit.buffered_len(),
            },
            #[cfg(feature = "pvault")]
            LedgerBackend::PVault => LedgerStats {
                backend: "pvault",
                indexed_accounts: 0,
                total_supply_minor: 0,
                cached_shards: 0,
                audit_buffered: self.audit.buffered_len(),
            },
            LedgerBackend::Unavailable(_) => LedgerStats {
                backend: "unavailable",
                indexed_accounts: 0,
                total_supply_minor: 0,
                cached_shards: 0,
                audit_buffered: self.audit.buffered_len(),
            },
        }
    }
}

impl InternalLedger {
    fn open(
        fs: Arc<PluginFs>,
        config: &JsonConfig<EconomyConfig>,
        wal_compact_threshold: usize,
    ) -> Self {
        let accounts =
            ShardedPlayerStore::<AccountData>::load(Arc::clone(&fs), "accounts", StorageFormat::Binary);
        let wal = AtomicTransferWal::open(Arc::clone(&fs), "transfers.wal", wal_compact_threshold);
        let baltop_store = DirtyStore::<BaltopSnapshot>::load(
            Arc::clone(&fs),
            "baltop_index.bin",
            StorageFormat::Binary,
        );

        let ranked = Arc::new(RankedIndex::new());
        let mut initial_dirty = false;
        let saved_entries = baltop_store.read(|d| d.entries.clone());
        if !saved_entries.is_empty() {
            ranked.bulk_load(saved_entries);
        } else if let Ok(uuids) = accounts.list_persisted_uuids() {
            for uuid in uuids {
                if let Ok(acc) = accounts.get_or_load(uuid)
                    && acc.initialized
                {
                    ranked.upsert_money(uuid, acc.balance);
                    initial_dirty = true;
                }
            }
        }

        // Краш-восстановление незавершённых переводов из WAL (идемпотентный roll-forward).
        let cur = config.read(|c| c.ledger.currency.id.clone());
        match wal.recover_pending() {
            Ok(pending) if !pending.is_empty() => {
                tracing::warn!(
                    plugin = "ExaEconomy",
                    count = pending.len(),
                    "recovering pending WAL transfers after ungraceful shutdown"
                );
                let now = unix_timestamp_secs();
                for tx in pending {
                    let _ = accounts.mutate(tx.from, |a| {
                        a.initialized = true;
                        a.currency = cur.clone();
                        a.balance = tx.from_after;
                        a.updated_at = now;
                    });
                    let _ = accounts.mutate(tx.to, |a| {
                        a.initialized = true;
                        a.currency = cur.clone();
                        a.balance = tx.to_after;
                        a.updated_at = now;
                    });
                    let _ = accounts.flush_player(tx.from);
                    let _ = accounts.flush_player(tx.to);
                    ranked.upsert_money(tx.from, tx.from_after);
                    ranked.upsert_money(tx.to, tx.to_after);
                    initial_dirty = true;
                    let _ = wal.commit(tx.tx_id);
                }
            }
            Ok(_) => {}
            Err(err) => {
                tracing::error!(
                    plugin = "ExaEconomy",
                    error = %err,
                    "failed to recover transfers.wal"
                );
            }
        }

        Self {
            accounts,
            wal,
            ranked,
            baltop_store,
            baltop_dirty: Arc::new(AtomicBool::new(initial_dirty)),
        }
    }

    #[inline]
    fn upsert_ranked(&self, uuid: ExaUuid, balance: Money) {
        self.ranked.upsert_money(uuid, balance);
        self.baltop_dirty.store(true, Ordering::Release);
    }

    fn ensure_account(
        &self,
        uuid: ExaUuid,
        config: &JsonConfig<EconomyConfig>,
    ) -> Result<AccountData, LedgerError> {
        if let Some(cached) = self
            .accounts
            .read_cached(uuid, |a| if a.initialized { Some(a.clone()) } else { None })
            .flatten()
        {
            return Ok(cached);
        }

        let (starting, cur) = config.read(|c| {
            (
                c.ledger.currency.starting_money(),
                c.ledger.currency.id.clone(),
            )
        });
        let (acc, was_new) = self
            .accounts
            .mutate_if(uuid, |acc| {
                if !acc.initialized {
                    init_if_needed(acc, starting, &cur);
                    ((acc.clone(), true), true)
                } else {
                    ((acc.clone(), false), false)
                }
            })
            .map_err(|e| LedgerError::Storage(e.to_string()))?;
        if was_new {
            self.upsert_ranked(uuid, acc.balance);
        }
        Ok(acc)
    }
}

fn init_if_needed(acc: &mut AccountData, starting: Money, currency: &str) {
    if !acc.initialized {
        acc.initialized = true;
        acc.currency = currency.to_owned();
        acc.balance = starting;
        acc.pay_enabled = true;
        acc.frozen = false;
        acc.updated_at = unix_timestamp_secs();
    }
}

#[cfg(feature = "pvault")]
fn pvault_raw_to_money(raw: u64) -> Money {
    Money::from_minor(i64::try_from(raw).unwrap_or(i64::MAX))
}

fn snapshot_ranked(ranked: &RankedIndex<ExaUuid>) -> Vec<(ExaUuid, i64)> {
    let len = ranked.len();
    ranked.top_n(len)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_fs(tag: &str) -> Arc<PluginFs> {
        let dir = std::env::temp_dir().join(format!(
            "exa_economy_test_{tag}_{}",
            unix_timestamp_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Arc::new(PluginFs::new("ExaEconomy", dir))
    }

    #[test]
    fn internal_ledger_wal_and_tax_invariant() {
        let fs = temp_fs("ledger");
        let cfg = Arc::new(JsonConfig::<EconomyConfig>::load(Arc::clone(&fs), "config.json"));
        let ledger = EconomyLedger::open(Arc::clone(&fs), Arc::clone(&cfg));

        let alice = ExaUuid::from_u128(1);
        let bob = ExaUuid::from_u128(2);

        // Простейший poll без async-рантайма (внутренний бэкенд не делает real-async I/O).
        fn rt_poll<F: std::future::Future>(fut: F) -> F::Output {
            let mut fut = std::pin::pin!(fut);
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            match fut.as_mut().poll(&mut cx) {
                std::task::Poll::Ready(v) => v,
                std::task::Poll::Pending => panic!("internal ledger future unexpectedly pending"),
            }
        }

        let a0 = rt_poll(ledger.balance(alice)).unwrap();
        assert_eq!(a0, Money::from_minor(10_000)); // default $100.00

        let r1 = rt_poll(ledger.deposit(
            alice,
            Money::from_minor(50_000),
            "test",
            Some("idem-1"),
        ))
        .unwrap();
        let r1_dup = rt_poll(ledger.deposit(
            alice,
            Money::from_minor(50_000),
            "test",
            Some("idem-1"),
        ))
        .unwrap();
        assert_eq!(r1.tx_id, r1_dup.tx_id);
        assert_eq!(r1.new_balance, Money::from_minor(60_000));

        let tx = rt_poll(ledger.transfer_with_fee(
            alice,
            bob,
            Money::from_minor(10_000),
            5.0,
            true,
            "pay",
        ))
        .unwrap();
        assert_eq!(tx.fee, Money::from_minor(500));
        assert_eq!(tx.net, Money::from_minor(9_500));
        assert_eq!(tx.from_after, Money::from_minor(50_000));
        assert_eq!(tx.to_after, Money::from_minor(19_500));

        ledger.set_frozen(alice, true).unwrap();
        let blocked = rt_poll(ledger.withdraw(alice, Money::from_minor(100), "blocked", None));
        assert_eq!(blocked, Err(LedgerError::AccountFrozen));
        let admin_ok =
            rt_poll(ledger.withdraw_admin(alice, Money::from_minor(100), "admin take", None))
                .unwrap();
        assert_eq!(admin_ok.new_balance, Money::from_minor(49_900));

        // Проверка казны: 5% от 10_000 = 500 minor должны были попасть в казну с источником "pay".
        let tr = ledger.treasury_snapshot();
        assert_eq!(tr.balance, Money::from_minor(500));
        assert_eq!(tr.total_collected, Money::from_minor(500));
        assert_eq!(tr.by_source.get("pay").copied(), Some(Money::from_minor(500)));

        // Проверка мультивалютности (extra_currencies).
        cfg.update_and_save(|c| {
            c.ledger.extra_currencies.insert(
                "gems".to_owned(),
                CurrencyConfig {
                    id: "gems".to_owned(),
                    symbol: "♦".to_owned(),
                    symbol_before: false,
                    decimals: 0,
                    thousands_separator: ",".to_owned(),
                    starting_balance: "5".to_owned(),
                    max_balance: "10000".to_owned(),
                },
            );
        })
        .unwrap();
        ledger.set_frozen(alice, false).unwrap();
        assert_eq!(
            rt_poll(ledger.balance_currency(alice, Some("gems"))).unwrap(),
            Money::from_minor(5)
        );
        rt_poll(ledger.deposit_currency(
            alice,
            Some("gems"),
            Money::from_minor(20),
            "quest",
            None,
            false,
        ))
        .unwrap();
        let gtx = rt_poll(ledger.transfer_currency(
            alice,
            bob,
            Some("gems"),
            Money::from_minor(10),
            0.0,
            false,
            "gift",
        ))
        .unwrap();
        assert_eq!(gtx.from_after, Money::from_minor(15));
        assert_eq!(gtx.to_after, Money::from_minor(15));
        assert_eq!(
            ledger.format_currency(Some("gems"), Money::from_minor(15)),
            "15♦"
        );
    }
}
