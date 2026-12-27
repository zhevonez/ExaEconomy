use std::collections::HashMap;
use std::sync::Arc;

use exa_core::prelude::*;
use serde::{Deserialize, Serialize};

use crate::ledger::EconomyLedger;
use crate::mailbox::{MailSource, MailboxService};

// ============================================================================
// Типизированные контракты ExaEconomy IPC v2 (канал "ExaEconomy")
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceReq {
    pub player: ExaUuid,
    #[serde(default)]
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceResp {
    pub balance_minor: i64,
    pub frozen: bool,
    pub formatted: String,
}

impl IpcRequest for BalanceReq {
    const OP: &'static str = "eco.balance";
    type Response = BalanceResp;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HasReq {
    pub player: ExaUuid,
    pub amount_minor: i64,
    #[serde(default)]
    pub currency: Option<String>,
}

impl IpcRequest for HasReq {
    const OP: &'static str = "eco.has";
    type Response = bool;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutateReq {
    pub player: ExaUuid,
    pub amount_minor: i64,
    pub reason: String,
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutateResp {
    pub tx_id: u64,
    pub new_balance_minor: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferReq {
    pub from: ExaUuid,
    pub to: ExaUuid,
    pub amount_minor: i64,
    pub reason: String,
    #[serde(default)]
    pub apply_tax: bool,
    #[serde(default)]
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransferResp {
    pub tx_id: u64,
    pub fee_minor: i64,
    pub from_after_minor: i64,
    pub to_after_minor: i64,
}

impl IpcRequest for TransferReq {
    const OP: &'static str = "eco.transfer";
    type Response = TransferResp;
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliverItemReq {
    pub player: ExaUuid,
    pub item: ItemSnapshot,
    pub note: String,
}

impl IpcRequest for DeliverItemReq {
    const OP: &'static str = "eco.mailbox.deliver_item";
    type Response = u64;
}

/// Создаёт `ExaIpcRouter` со всеми публичными экономическими эндпоинтами.
#[must_use]
pub fn build_ipc_router(
    ledger: Arc<EconomyLedger>,
    mailbox: Arc<MailboxService>,
    pay_tax_provider: Arc<dyn Fn() -> f64 + Send + Sync>,
) -> Arc<ExaIpcRouter> {
    let router = Arc::new(ExaIpcRouter::new());

    {
        let ledger = Arc::clone(&ledger);
        router.register_typed::<BalanceReq, _, _>(move |_sender, req| {
            let ledger = Arc::clone(&ledger);
            async move {
                let bal = ledger
                    .balance_currency(req.player, req.currency.as_deref())
                    .await
                    .map_err(|e| e.into_ipc_error())?;
                Ok(BalanceResp {
                    balance_minor: bal.minor(),
                    frozen: ledger.is_frozen(req.player),
                    formatted: ledger.format_currency(req.currency.as_deref(), bal),
                })
            }
        });
    }

    {
        let ledger = Arc::clone(&ledger);
        router.register_typed::<HasReq, _, _>(move |_sender, req| {
            let ledger = Arc::clone(&ledger);
            async move {
                ledger
                    .has_currency(
                        req.player,
                        req.currency.as_deref(),
                        Money::from_minor(req.amount_minor),
                    )
                    .await
                    .map_err(|e| e.into_ipc_error())
            }
        });
    }

    {
        let ledger = Arc::clone(&ledger);
        router.register::<MutateReq, MutateResp, _, _>("eco.deposit", move |sender, req| {
            let ledger = Arc::clone(&ledger);
            async move {
                let reason = format!("ipc({sender}): {}", req.reason);
                let receipt = ledger
                    .deposit_currency(
                        req.player,
                        req.currency.as_deref(),
                        Money::from_minor(req.amount_minor),
                        reason,
                        req.idempotency_key.as_deref(),
                        false,
                    )
                    .await
                    .map_err(|e| e.into_ipc_error())?;
                Ok(MutateResp {
                    tx_id: receipt.tx_id,
                    new_balance_minor: receipt.new_balance.minor(),
                })
            }
        });
    }

    {
        let ledger = Arc::clone(&ledger);
        router.register::<MutateReq, MutateResp, _, _>("eco.withdraw", move |sender, req| {
            let ledger = Arc::clone(&ledger);
            async move {
                let reason = format!("ipc({sender}): {}", req.reason);
                let receipt = ledger
                    .withdraw_currency(
                        req.player,
                        req.currency.as_deref(),
                        Money::from_minor(req.amount_minor),
                        reason,
                        req.idempotency_key.as_deref(),
                        false,
                    )
                    .await
                    .map_err(|e| e.into_ipc_error())?;
                Ok(MutateResp {
                    tx_id: receipt.tx_id,
                    new_balance_minor: receipt.new_balance.minor(),
                })
            }
        });
    }

    {
        let ledger = Arc::clone(&ledger);
        let tax_fn = Arc::clone(&pay_tax_provider);
        router.register_typed::<TransferReq, _, _>(move |sender, req| {
            let ledger = Arc::clone(&ledger);
            let tax_fn = Arc::clone(&tax_fn);
            async move {
                let fee_pct = if req.apply_tax { tax_fn() } else { 0.0 };
                let reason = format!("ipc({sender}): {}", req.reason);
                let r = ledger
                    .transfer_currency(
                        req.from,
                        req.to,
                        req.currency.as_deref(),
                        Money::from_minor(req.amount_minor),
                        fee_pct,
                        false,
                        reason,
                    )
                    .await
                    .map_err(|e| e.into_ipc_error())?;
                Ok(TransferResp {
                    tx_id: r.tx_id,
                    fee_minor: r.fee.minor(),
                    from_after_minor: r.from_after.minor(),
                    to_after_minor: r.to_after.minor(),
                })
            }
        });
    }

    {
        let mailbox = Arc::clone(&mailbox);
        router.register_typed::<DeliverItemReq, _, _>(move |sender, req| {
            let mailbox = Arc::clone(&mailbox);
            async move {
                let note = if req.note.trim().is_empty() {
                    format!("from {sender}")
                } else {
                    req.note
                };
                mailbox
                    .deliver_item(req.player, req.item, MailSource::IpcDelivery, note)
                    .map_err(|e| IpcError::internal(e.to_string()))
            }
        });
    }

    {
        let ledger = Arc::clone(&ledger);
        register_placeholder_endpoint(&router, move |_sender, req| {
            let ledger = Arc::clone(&ledger);
            async move {
                let mut values = HashMap::with_capacity(req.keys.len());
                let mut default_bal_cache: Option<(Money, u8)> = None;

                for raw_key in req.keys {
                    let key = raw_key.to_ascii_lowercase();
                    if key == "eco_total_supply" {
                        let clamped = ledger
                            .total_supply()
                            .clamp(i128::from(i64::MIN), i128::from(i64::MAX))
                            as i64;
                        values.insert(
                            raw_key,
                            ledger.format_currency(None, Money::from_minor(clamped)),
                        );
                        continue;
                    }

                    let Some(player_uuid) = req.player else {
                        continue;
                    };

                    match key.as_str() {
                        "eco_frozen" => {
                            values.insert(raw_key, ledger.is_frozen(player_uuid).to_string());
                        }
                        "eco_rank" => {
                            let rank_str = ledger
                                .rank_of(player_uuid)
                                .map_or_else(|| "-".to_owned(), |(rank, _)| rank.to_string());
                            values.insert(raw_key, rank_str);
                        }
                        "eco_balance" | "eco_balance_formatted" | "eco_balance_minor" => {
                            let (bal, dec) = match default_bal_cache {
                                Some(cached) => cached,
                                None => {
                                    let Ok(bal) = ledger.balance_currency(player_uuid, None).await
                                    else {
                                        continue;
                                    };
                                    let dec = ledger
                                        .resolve_currency(None)
                                        .map_or(2, |(_, cfg, _)| cfg.clamped_decimals());
                                    default_bal_cache = Some((bal, dec));
                                    (bal, dec)
                                }
                            };
                            let rendered = match key.as_str() {
                                "eco_balance" => bal.format_fixed(dec),
                                "eco_balance_formatted" => ledger.format_currency(None, bal),
                                _ => bal.minor().to_string(),
                            };
                            values.insert(raw_key, rendered);
                        }
                        _ => {
                            if let Some(cur) = key.strip_prefix("eco_balance_formatted_")
                                && let Ok(bal) =
                                    ledger.balance_currency(player_uuid, Some(cur)).await
                            {
                                values.insert(raw_key, ledger.format_currency(Some(cur), bal));
                            } else if let Some(cur) = key.strip_prefix("eco_balance_minor_")
                                && let Ok(bal) =
                                    ledger.balance_currency(player_uuid, Some(cur)).await
                            {
                                values.insert(raw_key, bal.minor().to_string());
                            } else if let Some(cur) = key.strip_prefix("eco_balance_")
                                && !cur.starts_with("formatted_")
                                && !cur.starts_with("minor_")
                                && let Some((_, cfg, _)) = ledger.resolve_currency(Some(cur))
                                && let Ok(bal) =
                                    ledger.balance_currency(player_uuid, Some(cur)).await
                            {
                                values.insert(raw_key, bal.format_fixed(cfg.clamped_decimals()));
                            }
                        }
                    }
                }

                Ok(PlaceholderBatchResp { values })
            }
        });
    }

    router
}
