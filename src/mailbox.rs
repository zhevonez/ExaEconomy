use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use exa_core::prelude::*;
use pumpkin_plugin_api::player::Player;
use serde::{Deserialize, Serialize};

use crate::config::EconomyConfig;
use crate::item_util::give_snapshot_or_overflow;
use crate::ledger::{EconomyLedger, LedgerError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MailSource {
    AuctionPurchase,
    AuctionExpired,
    AuctionCancelled,
    OrderFill,
    OrderRefund,
    TradeReturn,
    ShopOverflow,
    IpcDelivery,
    FailedRefund,
    Banknote,
}

impl MailSource {
    #[must_use]
    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::AuctionPurchase => "mail.source.ah_purchase",
            Self::AuctionExpired => "mail.source.ah_expired",
            Self::AuctionCancelled => "mail.source.ah_cancelled",
            Self::OrderFill => "mail.source.order_fill",
            Self::OrderRefund => "mail.source.order_refund",
            Self::TradeReturn => "mail.source.trade_return",
            Self::ShopOverflow => "mail.source.shop_overflow",
            Self::IpcDelivery => "mail.source.ipc",
            Self::FailedRefund => "mail.source.failed_refund",
            Self::Banknote => "mail.source.banknote",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum MailPayload {
    Item(ItemSnapshot),
    Currency { amount: Money, currency: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailEntry {
    pub id: u64,
    pub payload: MailPayload,
    pub source: MailSource,
    pub note: String,
    pub created_at: u64,
    /// `None` = хранится бессрочно (покупки, возвраты трейдов, исполненные заказы).
    /// `Some(ts)` = автоочистка после `ts` (например, просроченные лоты аукциона).
    pub expires_at: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MailboxData {
    pub entries: Vec<MailEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimOutcome {
    ClaimedItem { item_label: String, count: u32 },
    ClaimedCurrency { amount: Money },
    PartiallyClaimed { delivered_count: u32, remaining_count: u32 },
    InventoryFull,
    NotFound,
    Busy,
    Error(String),
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ClaimAllReport {
    pub items_claimed: usize,
    pub currency_claimed: Money,
    pub remaining: usize,
}

struct ClaimGuard<'a> {
    set: &'a Mutex<HashSet<u64>>,
    id: u64,
}

impl Drop for ClaimGuard<'_> {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Единое хранилище возврата предметов (с полным NBT) и невостребованных выплат.
pub struct MailboxService {
    store: Arc<ShardedPlayerStore<MailboxData>>,
    config: Arc<JsonConfig<EconomyConfig>>,
    next_id: AtomicU64,
    in_flight: Mutex<HashSet<u64>>,
}

impl MailboxService {
    #[must_use]
    pub fn open(fs: Arc<PluginFs>, config: Arc<JsonConfig<EconomyConfig>>) -> Arc<Self> {
        let store = ShardedPlayerStore::<MailboxData>::load(fs, "mailbox", StorageFormat::Binary);
        // Монотонная база на основе времени + счётчика, чтобы ID не пересекались после рестарта.
        let seed = unix_timestamp_secs().saturating_mul(100_000).max(1);
        Arc::new(Self {
            store,
            config,
            next_id: AtomicU64::new(seed),
            in_flight: Mutex::new(HashSet::new()),
        })
    }

    #[must_use]
    pub fn store(&self) -> &Arc<ShardedPlayerStore<MailboxData>> {
        &self.store
    }

    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::SeqCst)
    }

    /// Доставляет предмет (с полным NBT) в почту игрока.
    pub fn deliver_item(
        &self,
        owner: ExaUuid,
        item: ItemSnapshot,
        source: MailSource,
        note: impl Into<String>,
    ) -> ExaResult<u64> {
        let now = unix_timestamp_secs();
        let expires_at = if source == MailSource::AuctionExpired {
            let days = self
                .config
                .read(|c| c.mailbox.expired_listing_retention_days);
            if days > 0 {
                Some(now.saturating_add(days.saturating_mul(86_400)))
            } else {
                None
            }
        } else {
            None
        };

        let id = self.alloc_id();
        let entry = MailEntry {
            id,
            payload: MailPayload::Item(item),
            source,
            note: note.into(),
            created_at: now,
            expires_at,
        };
        self.store.mutate(owner, |data| {
            data.entries.push(entry);
        })?;
        let _ = self.store.flush_player(owner);
        Ok(id)
    }

    /// Доставляет невостребованную сумму (например, при ошибке IPC-выплаты или оффлайн-возврате).
    pub fn deliver_currency(
        &self,
        owner: ExaUuid,
        amount: Money,
        currency: impl Into<String>,
        source: MailSource,
        note: impl Into<String>,
    ) -> ExaResult<u64> {
        if !amount.is_positive() {
            return Ok(0);
        }
        let now = unix_timestamp_secs();
        let id = self.alloc_id();
        let entry = MailEntry {
            id,
            payload: MailPayload::Currency {
                amount,
                currency: currency.into(),
            },
            source,
            note: note.into(),
            created_at: now,
            expires_at: None,
        };
        self.store.mutate(owner, |data| {
            data.entries.push(entry);
        })?;
        let _ = self.store.flush_player(owner);
        Ok(id)
    }

    /// Возвращает актуальный (очищенный от истёкших) список посылок игрока.
    pub fn list(&self, owner: ExaUuid) -> Vec<MailEntry> {
        let now = unix_timestamp_secs();
        if let Some(Some(entries)) = self.store.read_cached(owner, |data| {
            let has_expired = data
                .entries
                .iter()
                .any(|e| e.expires_at.is_some_and(|exp| exp <= now));
            if has_expired {
                None
            } else {
                Some(data.entries.clone())
            }
        }) {
            return entries;
        }
        self.store
            .mutate_if(owner, |data| {
                let before = data.entries.len();
                data.entries
                    .retain(|e| e.expires_at.is_none_or(|exp| exp > now));
                (data.entries.clone(), data.entries.len() != before)
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn count(&self, owner: ExaUuid) -> usize {
        let now = unix_timestamp_secs();
        if let Some(cnt) = self.store.read_cached(owner, |data| {
            data.entries
                .iter()
                .filter(|e| e.expires_at.is_none_or(|exp| exp > now))
                .count()
        }) {
            return cnt;
        }
        self.store
            .get_or_load(owner)
            .map_or(0, |d| {
                d.entries
                    .iter()
                    .filter(|e| e.expires_at.is_none_or(|exp| exp > now))
                    .count()
            })
    }

    /// Атомарно забирает одну посылку по `mail_id` (защищено от double-click и переполнения инвентаря).
    pub async fn claim_one(
        &self,
        player: &Player,
        ledger: &EconomyLedger,
        mail_id: u64,
    ) -> ClaimOutcome {
        {
            let mut set = self.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
            if !set.insert(mail_id) {
                return ClaimOutcome::Busy;
            }
        }
        let _guard = ClaimGuard {
            set: &self.in_flight,
            id: mail_id,
        };

        let owner = ExaUuid::from_wit(player.get_id());
        let extracted = self.store.mutate_if(owner, |data| {
            if let Some(pos) = data.entries.iter().position(|e| e.id == mail_id) {
                (Some(data.entries.remove(pos)), true)
            } else {
                (None, false)
            }
        });

        let entry = match extracted {
            Ok(Some(e)) => e,
            Ok(None) => return ClaimOutcome::NotFound,
            Err(err) => return ClaimOutcome::Error(err.to_string()),
        };

        let now = unix_timestamp_secs();
        if entry.expires_at.is_some_and(|exp| exp <= now) {
            let _ = self.store.flush_player(owner);
            return ClaimOutcome::NotFound;
        }

        match &entry.payload {
            MailPayload::Item(snap) => {
                let original_count = snap.count();
                let label = snap.short_label();
                let pinv = player.get_inventory();
                match give_snapshot_or_overflow(&pinv, snap).await {
                    Ok(None) => {
                        pinv.sync();
                        let _ = self.store.flush_player(owner);
                        ClaimOutcome::ClaimedItem {
                            item_label: label,
                            count: original_count,
                        }
                    }
                    Ok(Some(leftover)) => {
                        let rem = leftover.count();
                        let mut reinsert = entry.clone();
                        reinsert.payload = MailPayload::Item(leftover);
                        let _ = self.store.mutate(owner, |data| {
                            data.entries.insert(0, reinsert);
                        });
                        let _ = self.store.flush_player(owner);
                        if rem >= original_count {
                            ClaimOutcome::InventoryFull
                        } else {
                            pinv.sync();
                            ClaimOutcome::PartiallyClaimed {
                                delivered_count: original_count.saturating_sub(rem),
                                remaining_count: rem,
                            }
                        }
                    }
                    Err(err) => {
                        let _ = self.store.mutate(owner, |data| {
                            data.entries.insert(0, entry);
                        });
                        ClaimOutcome::Error(err.to_string())
                    }
                }
            }
            MailPayload::Currency { amount, currency } => {
                let amt = *amount;
                let cur_opt = if currency.trim().is_empty() {
                    None
                } else {
                    Some(currency.as_str())
                };
                match ledger
                    .deposit_currency(
                        owner,
                        cur_opt,
                        amt,
                        format!("mailbox claim #{mail_id}"),
                        None,
                        false,
                    )
                    .await
                {
                    Ok(_) => {
                        let _ = self.store.flush_player(owner);
                        ClaimOutcome::ClaimedCurrency { amount: amt }
                    }
                    Err(LedgerError::AccountFrozen) => {
                        let _ = self.store.mutate(owner, |data| {
                            data.entries.insert(0, entry);
                        });
                        ClaimOutcome::Error("account frozen".to_owned())
                    }
                    Err(err) => {
                        let _ = self.store.mutate(owner, |data| {
                            data.entries.insert(0, entry);
                        });
                        ClaimOutcome::Error(err.to_string())
                    }
                }
            }
        }
    }

    /// Забирает максимум посылок, которые помещаются в инвентарь игрока, и всю невостребованную валюту.
    pub async fn claim_all(&self, player: &Player, ledger: &EconomyLedger) -> ClaimAllReport {
        let owner = ExaUuid::from_wit(player.get_id());
        let ids: Vec<u64> = self.list(owner).into_iter().map(|e| e.id).collect();
        let mut report = ClaimAllReport::default();

        for id in ids {
            match self.claim_one(player, ledger, id).await {
                ClaimOutcome::ClaimedItem { .. } | ClaimOutcome::PartiallyClaimed { .. } => {
                    report.items_claimed += 1;
                }
                ClaimOutcome::ClaimedCurrency { amount } => {
                    report.currency_claimed = report.currency_claimed.saturating_add(amount);
                }
                ClaimOutcome::InventoryFull
                | ClaimOutcome::Busy
                | ClaimOutcome::Error(_)
                | ClaimOutcome::NotFound => {}
            }
        }

        report.remaining = self.count(owner);
        report
    }

    /// Утилита безопасной выдачи стака: сначала в инвентарь, при нехватке места — гарантированно в `Mailbox`.
    pub async fn give_or_mail(
        &self,
        player: &Player,
        snap: &ItemSnapshot,
        source: MailSource,
        note: impl Into<String>,
    ) -> ExaResult<bool> {
        let owner = ExaUuid::from_wit(player.get_id());
        let pinv = player.get_inventory();
        match give_snapshot_or_overflow(&pinv, snap).await? {
            None => {
                pinv.sync();
                Ok(true)
            }
            Some(leftover) => {
                self.deliver_item(owner, leftover, source, note)?;
                Ok(false)
            }
        }
    }

    pub fn flush_all(&self) -> ExaResult<usize> {
        self.store.flush_dirty()
    }
}
