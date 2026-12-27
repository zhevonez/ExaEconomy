use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use exa_core::prelude::*;
use pumpkin_plugin_api::ItemStack;
use pumpkin_plugin_api::player::Player;
use serde::{Deserialize, Serialize};

use crate::config::EconomyConfig;
use crate::ledger::{EconomyLedger, LedgerError};
use crate::mailbox::{MailSource, MailboxService};

const PDC_NOTE_ID_KEY: &str = "banknote_id";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BanknoteRecord {
    pub id: u64,
    pub amount: Money,
    pub currency: String,
    pub issuer_name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BanknotesData {
    pub next_id: u64,
    pub active: BTreeMap<u64, BanknoteRecord>,
}

#[derive(Debug, Clone)]
pub struct IssueOutcome {
    pub note_id: u64,
    pub amount: Money,
    pub delivered_to_mail: bool,
}

#[derive(Debug, Clone)]
pub enum BanknoteError {
    InvalidAmount,
    AmountOutOfRange { min: Money, max: Money },
    Ledger(LedgerError),
    Internal(String),
}

#[derive(Debug, Clone)]
pub enum RedeemOutcome {
    NotABanknote,
    Busy,
    InvalidOrUsed,
    Redeemed {
        amount: Money,
        currency: String,
        issuer_name: String,
        new_balance: Money,
    },
    SentToMailbox {
        amount: Money,
        currency: String,
    },
    LedgerFailed(LedgerError),
}

struct NoteGuard<'a> {
    set: &'a Mutex<HashSet<u64>>,
    id: u64,
}

impl Drop for NoteGuard<'_> {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Сервис физических банкнот/чеков (`banknotes.bin` + PDC-метка `ExaEconomy:banknote_id`).
/// Защищён от дюпа: каждый чек имеет уникальный `note_id`, который атомарно удаляется из реестра
/// и сбрасывается на диск до зачисления средств игроку.
pub struct BanknoteService {
    store: Arc<DirtyStore<BanknotesData>>,
    pdc: ExaPdc,
    config: Arc<JsonConfig<EconomyConfig>>,
    ledger: Arc<EconomyLedger>,
    mailbox: Arc<MailboxService>,
    i18n: Arc<I18n>,
    in_flight: Mutex<HashSet<u64>>,
}

impl BanknoteService {
    #[must_use]
    pub fn open(
        fs: Arc<PluginFs>,
        config: Arc<JsonConfig<EconomyConfig>>,
        ledger: Arc<EconomyLedger>,
        mailbox: Arc<MailboxService>,
        i18n: Arc<I18n>,
    ) -> Arc<Self> {
        let store =
            DirtyStore::<BanknotesData>::load(fs, "banknotes.bin", StorageFormat::Binary);
        Arc::new(Self {
            store,
            pdc: ExaPdc::new("ExaEconomy"),
            config,
            ledger,
            mailbox,
            i18n,
            in_flight: Mutex::new(HashSet::new()),
        })
    }

    pub fn register_autosave(&self, app: &ExaApp<EconomyConfig>) {
        app.track_dirty(&self.store, Some(20 * 30));
    }

    pub fn flush(&self) {
        let _ = self.store.flush();
    }

    /// Количество активных необналиченных чеков и их суммарная стоимость в основной валюте.
    #[must_use]
    pub fn active_stats(&self) -> (usize, Money) {
        self.store.read(|d| {
            let count = d.active.len();
            let total = d
                .active
                .values()
                .fold(Money::ZERO, |acc, r| acc.saturating_add(r.amount));
            (count, total)
        })
    }

    /// Проверяет, помечен ли предмет как банкнота `ExaEconomy`.
    pub async fn note_id_of(&self, stack: &ItemStack) -> Option<u64> {
        let raw = self.pdc.get_long(stack, PDC_NOTE_ID_KEY).await?;
        u64::try_from(raw).ok().filter(|&v| v > 0)
    }

    /// Выпускает физическую банкноту на указанную сумму (списывая её со счёта игрока).
    pub async fn issue_note(
        &self,
        player: &Player,
        amount: Money,
        locale: &str,
    ) -> Result<IssueOutcome, BanknoteError> {
        if !amount.is_positive() {
            return Err(BanknoteError::InvalidAmount);
        }

        let (min_amt, max_amt) = self.config.read(|c| {
            let min = c
                .ledger
                .currency
                .parse_amount(&c.ledger.banknotes_min_amount)
                .unwrap_or_else(|| Money::from_minor(1));
            let max = c
                .ledger
                .currency
                .parse_amount(&c.ledger.banknotes_max_amount)
                .unwrap_or_else(|| c.ledger.currency.max_money());
            (min, max)
        });
        if amount < min_amt || amount > max_amt {
            return Err(BanknoteError::AmountOutOfRange {
                min: min_amt,
                max: max_amt,
            });
        }

        let uuid = ExaUuid::from_wit(player.get_id());
        let name = player.get_name();
        let currency = self.ledger.currency_id();

        self.ledger
            .withdraw(uuid, amount, "banknote issue", None)
            .await
            .map_err(BanknoteError::Ledger)?;

        let note_id = self.store.mutate(|d| {
            d.next_id = d.next_id.saturating_add(1).max(1);
            let id = d.next_id;
            d.active.insert(
                id,
                BanknoteRecord {
                    id,
                    amount,
                    currency: currency.clone(),
                    issuer_name: name.clone(),
                },
            );
            id
        });
        if let Err(err) = self.store.flush() {
            // Откатываем запись и возвращаем средства, если диск недоступен.
            self.store.mutate(|d| {
                d.active.remove(&note_id);
            });
            let _ = self
                .ledger
                .deposit_admin(uuid, amount, "banknote flush-fail refund", None)
                .await;
            return Err(BanknoteError::Internal(err.to_string()));
        }

        let stack = self
            .build_note_stack(note_id, amount, &name, locale)
            .await;

        let pinv = player.get_inventory();
        let delivered_to_mail = if let Some(leftover) = pinv.give_item(stack, false).await {
            match ItemSnapshot::from_stack(&leftover).await {
                Ok(Some(snap)) => {
                    if let Err(mail_err) = self.mailbox.deliver_item(
                        uuid,
                        snap,
                        MailSource::Banknote,
                        format!("Banknote #{note_id}"),
                    ) {
                        self.store.mutate(|d| {
                            d.active.remove(&note_id);
                        });
                        let _ = self.store.flush();
                        let _ = self
                            .ledger
                            .deposit_admin(uuid, amount, "banknote mail-fail refund", None)
                            .await;
                        return Err(BanknoteError::Internal(mail_err.to_string()));
                    }
                    true
                }
                _ => {
                    self.store.mutate(|d| {
                        d.active.remove(&note_id);
                    });
                    let _ = self.store.flush();
                    let _ = self
                        .ledger
                        .deposit_admin(uuid, amount, "banknote snap-fail refund", None)
                        .await;
                    return Err(BanknoteError::Internal(
                        "failed to snapshot banknote overflow".to_owned(),
                    ));
                }
            }
        } else {
            pinv.sync();
            false
        };

        Ok(IssueOutcome {
            note_id,
            amount,
            delivered_to_mail,
        })
    }

    async fn build_note_stack(
        &self,
        note_id: u64,
        amount: Money,
        issuer_name: &str,
        locale: &str,
    ) -> ItemStack {
        let amt_str = self.ledger.format_money(amount);
        let id_str = note_id.to_string();
        let title = self
            .i18n
            .tr(locale, "banknote.item_title", &[("amount", &amt_str)]);
        let lore_issuer = self
            .i18n
            .tr(locale, "banknote.item_lore_issuer", &[("player", issuer_name)]);
        let lore_id = self
            .i18n
            .tr(locale, "banknote.item_lore_id", &[("id", &id_str)]);
        let lore_hint = self.i18n.tr(locale, "banknote.item_lore_hint", &[]);

        let stack = GuiItemSpec::new("minecraft:paper", 1)
            .name(title)
            .lore([lore_issuer, lore_id, lore_hint])
            .glint(true)
            .build_stack()
            .await;
        self.pdc
            .set_long(&stack, PDC_NOTE_ID_KEY, note_id as i64)
            .await;
        stack
    }

    /// Обналичивает банкноту из основной руки игрока.
    pub async fn redeem_main_hand(&self, player: &Player) -> RedeemOutcome {
        let pinv = player.get_inventory();
        let Some(hand_stack) = pinv.get_main_hand() else {
            return RedeemOutcome::NotABanknote;
        };
        let Some(note_id) = self.note_id_of(&hand_stack).await else {
            return RedeemOutcome::NotABanknote;
        };

        {
            let mut set = self.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
            if !set.insert(note_id) {
                return RedeemOutcome::Busy;
            }
        }
        let _guard = NoteGuard {
            set: &self.in_flight,
            id: note_id,
        };

        // Повторная верификация предмета в руке (TOCTOU-защита).
        let Some(verify_stack) = pinv.get_main_hand() else {
            return RedeemOutcome::NotABanknote;
        };
        if self.note_id_of(&verify_stack).await != Some(note_id) {
            return RedeemOutcome::NotABanknote;
        }
        let hand_snap = match ItemSnapshot::from_stack(&verify_stack).await {
            Ok(Some(s)) => s,
            _ => return RedeemOutcome::NotABanknote,
        };

        // Атомарно забираем запись из реестра и сбрасываем на диск ДО выплаты.
        let record_opt = self.store.mutate_if(|d| match d.active.remove(&note_id) {
            Some(rec) => (Some(rec), true),
            None => (None, false),
        });
        let Some(rec) = record_opt else {
            // Дюпнутая или уже обналиченная бумага — убираем 1 шт. из руки, чтобы не захламлять.
            consume_one_from_main_hand(&pinv, &hand_snap).await;
            return RedeemOutcome::InvalidOrUsed;
        };
        let _ = self.store.flush();

        // Списываем 1 банкноту из руки.
        consume_one_from_main_hand(&pinv, &hand_snap).await;

        let uuid = ExaUuid::from_wit(player.get_id());
        let cur_opt = if rec.currency.trim().is_empty() {
            None
        } else {
            Some(rec.currency.as_str())
        };
        let idem_key = format!("banknote_redeem:{}", rec.id);

        match self
            .ledger
            .deposit_currency(
                uuid,
                cur_opt,
                rec.amount,
                format!("banknote #{} (from {})", rec.id, rec.issuer_name),
                Some(&idem_key),
                false,
            )
            .await
        {
            Ok(receipt) => RedeemOutcome::Redeemed {
                amount: rec.amount,
                currency: rec.currency,
                issuer_name: rec.issuer_name,
                new_balance: receipt.new_balance,
            },
            Err(err @ (LedgerError::AccountFrozen | LedgerError::MaxBalanceExceeded)) => {
                // Восстанавливаем запись и возвращаем банкноту в инвентарь/почту.
                let restored_id = rec.id;
                self.store.mutate(|d| {
                    d.active.insert(restored_id, rec);
                });
                let _ = self.store.flush();
                let one_snap = hand_snap.with_count(1);
                if let Some(one_stack) = one_snap.to_stack() {
                    if let Some(leftover) = pinv.give_item(one_stack, false).await {
                        if let Ok(Some(l_snap)) = ItemSnapshot::from_stack(&leftover).await {
                            let _ = self.mailbox.deliver_item(
                                uuid,
                                l_snap,
                                MailSource::Banknote,
                                format!("Banknote #{restored_id} return"),
                            );
                        }
                    } else {
                        pinv.sync();
                    }
                }
                RedeemOutcome::LedgerFailed(err)
            }
            Err(_) => {
                let _ = self.mailbox.deliver_currency(
                    uuid,
                    rec.amount,
                    rec.currency.clone(),
                    MailSource::Banknote,
                    format!("Banknote #{}", rec.id),
                );
                RedeemOutcome::SentToMailbox {
                    amount: rec.amount,
                    currency: rec.currency,
                }
            }
        }
    }
}

async fn consume_one_from_main_hand(
    pinv: &pumpkin_plugin_api::inventory::PlayerInventory,
    snap: &ItemSnapshot,
) {
    let cnt = snap.count();
    if cnt <= 1 {
        pinv.set_main_hand(None).await;
    } else {
        let next = (cnt - 1).min(u32::from(u8::MAX)) as u8;
        pinv.set_main_hand(snap.with_count(next).to_stack()).await;
    }
    pinv.sync();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banknotes_registry_single_use_invariant() {
        let dir = std::env::temp_dir().join(format!(
            "exa_eco_banknotes_test_{}",
            unix_timestamp_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let fs = Arc::new(PluginFs::new("ExaEconomy", dir));
        let store =
            DirtyStore::<BanknotesData>::load(Arc::clone(&fs), "banknotes.bin", StorageFormat::Binary);

        let id = store.mutate(|d| {
            d.next_id += 1;
            let nid = d.next_id;
            d.active.insert(
                nid,
                BanknoteRecord {
                    id: nid,
                    amount: Money::from_minor(50_000),
                    currency: "coins".to_owned(),
                    issuer_name: "Alice".to_owned(),
                },
            );
            nid
        });
        store.flush().unwrap();

        let first = store.mutate_if(|d| match d.active.remove(&id) {
            Some(r) => (Some(r), true),
            None => (None, false),
        });
        let second = store.mutate_if(|d| match d.active.remove(&id) {
            Some(r) => (Some(r), true),
            None => (None, false),
        });
        assert!(first.is_some());
        assert!(second.is_none());
    }
}
