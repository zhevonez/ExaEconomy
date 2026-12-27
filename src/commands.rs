use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use exa_core::prelude::*;
use pumpkin_plugin_api::command::{
    ArgumentType, Command, CommandError, CommandNode, CommandSender, CommandSuggestion,
    CommandSuggestions, ConsumedArgs, StringType, SuggestionRequest,
};
use pumpkin_plugin_api::commands::CommandSuggestionHandler;
use pumpkin_plugin_api::player::Player;
use pumpkin_plugin_api::{Context, Server};

use crate::banknotes::{BanknoteError, BanknoteService, RedeemOutcome};
use crate::config::EconomyConfig;
use crate::item_util::{normalize_item_key, short_item_key};
use crate::ledger::{EconomyLedger, LedgerError};
use crate::mailbox::MailboxService;
use crate::market::{
    AuctionService, ListingCategory, ListingSort, OfflineSummaryStore, OrderService,
};
use crate::market_gui::{MarketGuiScreen, MarketTab, send_market_error};
use crate::shop::ShopService;
use crate::trade::TradeService;

/// Общее разделяемое состояние плагина, передаваемое во все обработчики команд и событий.
pub struct EcoState {
    pub app: Arc<ExaApp<EconomyConfig>>,
    pub name_cache: Arc<PlayerNameCache>,
    pub bossbar: Arc<BossBarManager>,
    pub ledger: Arc<EconomyLedger>,
    pub mailbox: Arc<MailboxService>,
    pub banknotes: Arc<BanknoteService>,
    pub offline_summaries: Arc<OfflineSummaryStore>,
    pub shop: Arc<ShopService>,
    pub trade: Arc<TradeService>,
    pub auction: Arc<AuctionService>,
    pub orders: Arc<OrderService>,
    pub ipc_router: Arc<ExaIpcRouter>,
    pub pending_pay: PendingMap<ExaUuid, PendingPay>,
    pub pay_cooldowns: CooldownMap<ExaUuid>,
}

#[derive(Debug, Clone)]
pub struct PendingPay {
    pub target_uuid: ExaUuid,
    pub target_name: String,
    pub amount: Money,
}

fn sender_locale(app: &ExaApp<EconomyConfig>, sender: &CommandSender) -> String {
    match sender.as_player() {
        Some(p) => app.player_langs.resolve_for_player(&p),
        None => app.i18n.default_locale(),
    }
}

/// Регистрирует команды `ExaEconomy` с учётом переключателей `config.modules.*`.
pub async fn register_all_commands(context: &Context, state: Arc<EcoState>) {
    let modules = state.app.config.read(|c| c.modules.clone());
    let suggest_players = ExaPlayerSuggest::new(Some(Arc::clone(&state.name_cache)));

    // 1. Корневая команда `/exaeconomy` (`/ee`) — регистрируется всегда
    let mut help_entries = vec![
        HelpEntry::new("/exaeconomy about", "Plugin info").desc_key("help.about"),
        HelpEntry::new("/exaeconomy lang [auto|code]", "Switch language").desc_key("help.lang"),
        HelpEntry::new("/exaeconomy mailbox", "Open your item & currency mailbox")
            .desc_key("help.mailbox"),
        HelpEntry::new("/exaeconomy reload", "Reload config, locales and shops")
            .desc_key("help.reload")
            .perm("admin"),
        HelpEntry::new("/exaeconomy status", "Show economy diagnostics")
            .desc_key("help.status")
            .perm("admin"),
    ];
    if modules.economy_commands {
        help_entries.push(
            HelpEntry::new("/balance [player|history]", "Check balance")
                .desc_key("help.balance")
                .perm("balance"),
        );
        help_entries.push(
            HelpEntry::new("/pay <player> <amount>", "Transfer money")
                .desc_key("help.pay")
                .perm("pay"),
        );
        help_entries.push(
            HelpEntry::new("/baltop [page]", "Richest players leaderboard")
                .desc_key("help.baltop")
                .perm("baltop"),
        );
        help_entries.push(
            HelpEntry::new("/transactions", "Personal transaction history")
                .desc_key("help.transactions")
                .perm("transactions"),
        );
        help_entries.push(
            HelpEntry::new("/currencies [bal|pay|give|take|set]", "Extra currencies")
                .desc_key("help.currencies")
                .perm("currencies"),
        );
        help_entries.push(
            HelpEntry::new(
                "/eco <give|giveall|take|set|reset|freeze|history|treasury|boost|metrics>",
                "Admin economy",
            )
            .desc_key("help.eco")
            .perm("admin"),
        );
    }
    if modules.banknotes {
        help_entries.push(
            HelpEntry::new("/withdraw <amount>", "Issue a physical banknote")
                .desc_key("help.withdraw")
                .perm("withdraw"),
        );
        help_entries.push(
            HelpEntry::new("/redeem", "Redeem banknote in hand")
                .desc_key("help.redeem")
                .perm("withdraw"),
        );
    }
    if modules.trade {
        help_entries.push(
            HelpEntry::new("/trade <player|accept|deny|toggle>", "Safe P2P trade")
                .desc_key("help.trade")
                .perm("trade"),
        );
    }
    if modules.shop {
        help_entries.push(
            HelpEntry::new("/shop [category]", "Open server shop")
                .desc_key("help.shop")
                .perm("shop"),
        );
        help_entries.push(
            HelpEntry::new("/sell [hand|all|gui]", "Sell items to server")
                .desc_key("help.sell")
                .perm("sell"),
        );
    }
    if modules.auction {
        help_entries.push(
            HelpEntry::new(
                "/ah [sell|price|watch|watchlist|my|search|cancel|history]",
                "Auction house & market",
            )
            .desc_key("help.ah")
            .perm("ah.use"),
        );
    }
    if modules.buy_orders {
        help_entries.push(
            HelpEntry::new("/orders [create|fill|cancel|my]", "Buy orders exchange")
                .desc_key("help.orders")
                .perm("orders.use"),
        );
    }

    let root = Command::new(&["exaeconomy".into(), "ee".into()], "ExaEconomy main command")
        .execute(state.app.kit.help_node_handler_fallback(Arc::clone(&state)))
        .then(state.app.kit.about_node("about"))
        .then(state.app.kit.help_node("help", help_entries))
        .then(state.app.kit.lang_node("lang", None))
        .then(state.app.kit.style_node("style", "admin"))
        .then(CommandNode::literal("reload").execute(cmd_fn(
            Arc::clone(&state),
            |st, sender, _server, _args| async move {
                require_perm(&sender, st.app.perms, "admin").await?;
                let loc = sender_locale(&st.app, &sender);
                if let Err(err) = st.app.config.reload() {
                    let msg = st
                        .app
                        .i18n
                        .tr(&loc, "cmd.reload.fail", &[("error", &err.to_string())]);
                    send_reply(&sender, st.app.prefix().legacy(&msg));
                    return Ok(0);
                }
                let (def_lang, raw_pfx) = st
                    .app
                    .config
                    .read(|c| (c.general.default_language.clone(), c.general.prefix.clone()));
                st.app.i18n.set_default_locale(&def_lang);
                st.app.i18n.reload();
                st.app.kit.set_custom_prefix(ExaPrefix::from_legacy(raw_pfx));
                st.shop.reload_catalog();
                let msg = st.app.i18n.tr(&loc, "cmd.reload.ok", &[]);
                send_reply(&sender, st.app.prefix().legacy(&msg));
                Ok(1)
            },
        )))
        .then(CommandNode::literal("status").execute(cmd_fn(
            Arc::clone(&state),
            |st, sender, _server, _args| async move {
                require_perm(&sender, st.app.perms, "admin").await?;
                let loc = sender_locale(&st.app, &sender);
                let stats = st.ledger.stats();
                let supply = st
                    .ledger
                    .format_money(Money::from_minor(stats.total_supply_minor.clamp(
                        i128::from(i64::MIN),
                        i128::from(i64::MAX),
                    ) as i64));
                let msg = st.app.i18n.tr(
                    &loc,
                    "cmd.status",
                    &[
                        ("backend", stats.backend),
                        ("accounts", &stats.indexed_accounts.to_string()),
                        ("supply", &supply),
                        ("shards", &stats.cached_shards.to_string()),
                        ("audit", &stats.audit_buffered.to_string()),
                    ],
                );
                send_reply(&sender, st.app.prefix().legacy(&msg));
                Ok(1)
            },
        )))
        .then(CommandNode::literal("mailbox").execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            None,
            |st, player, server, _args| async move {
                open_market(&st, &server, &player, MarketTab::Mailbox, None).await;
                Ok(1)
            },
        )));
    state.app.register_command(context, root, "use").await;

    // 2. Модуль базовой экономики: /balance, /pay, /baltop, /transactions, /currencies, /eco
    if modules.economy_commands {
        register_balance_cmd(context, Arc::clone(&state), suggest_players.clone()).await;
        register_pay_cmd(context, Arc::clone(&state), suggest_players.clone()).await;
        register_baltop_cmd(context, Arc::clone(&state)).await;
        register_transactions_cmd(context, Arc::clone(&state)).await;
        register_currencies_cmd(context, Arc::clone(&state), suggest_players.clone()).await;
        register_eco_admin_cmd(context, Arc::clone(&state), suggest_players.clone()).await;
    }

    // 2b. Модуль физических банкнот: /withdraw, /redeem
    if modules.banknotes {
        register_banknote_cmds(context, Arc::clone(&state)).await;
    }

    // 3. Модуль P2P-трейдов: /trade
    if modules.trade {
        register_trade_cmd(context, Arc::clone(&state), suggest_players.clone()).await;
    }

    // 4. Модуль серверного магазина: /shop, /sell
    if modules.shop {
        register_shop_cmds(context, Arc::clone(&state)).await;
    }

    // 5. Модуль аукциона Buy-Now: /ah
    if modules.auction {
        register_ah_cmd(context, Arc::clone(&state)).await;
    }

    // 6. Модуль заказов на скупку: /orders
    if modules.buy_orders {
        register_orders_cmd(context, Arc::clone(&state)).await;
    }
}

trait RootFallbackExt {
    fn help_node_handler_fallback(
        &self,
        state: Arc<EcoState>,
    ) -> impl pumpkin_plugin_api::commands::CommandHandler;
}

impl RootFallbackExt for ExaCommandKit {
    fn help_node_handler_fallback(
        &self,
        state: Arc<EcoState>,
    ) -> impl pumpkin_plugin_api::commands::CommandHandler {
        cmd_fn(state, |st, sender, _server, _args| async move {
            let loc = sender_locale(&st.app, &sender);
            let msg = st.app.i18n.tr(&loc, "cmd.root_hint", &[]);
            send_reply(&sender, st.app.prefix().legacy(&msg));
            Ok(1)
        })
    }
}

async fn resolve_target(
    state: &EcoState,
    server: &Server,
    raw_name: &str,
) -> Option<(ExaUuid, String)> {
    if let Some(p) = server.get_player_by_name(raw_name) {
        let u = ExaUuid::from_wit(p.get_id());
        let name = p.get_name();
        state.name_cache.record(u, &name);
        return Some((u, name));
    }
    if let Some(u) = state.name_cache.uuid_by_name(raw_name) {
        let display = state
            .name_cache
            .name_by_uuid(u)
            .unwrap_or_else(|| raw_name.to_owned());
        return Some((u, display));
    }
    if let Some(u) = ExaUuid::parse(raw_name) {
        let display = state
            .name_cache
            .name_by_uuid(u)
            .unwrap_or_else(|| u.to_string());
        return Some((u, display));
    }
    None
}

async fn register_balance_cmd(
    context: &Context,
    state: Arc<EcoState>,
    suggest_players: ExaPlayerSuggest,
) {
    let cmd = Command::new(
        &["balance".into(), "bal".into(), "money".into()],
        "View player balance",
    )
    .execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("balance"),
        |st, player, _server, _args| async move {
            let uuid = ExaUuid::from_wit(player.get_id());
            let loc = st.app.player_langs.resolve_for_player(&player);
            match st.ledger.balance(uuid).await {
                Ok(bal) => {
                    let bal_s = st.ledger.format_money(bal);
                    let msg = st
                        .app
                        .i18n
                        .tr(&loc, "cmd.balance.self", &[("balance", &bal_s)]);
                    st.app.prefix().send(&player, &msg);
                }
                Err(err) => send_ledger_err_player(&st, &player, &loc, &err),
            }
            Ok(1)
        },
    ))
    .then(CommandNode::literal("history").execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("transactions"),
        |st, player, _server, _args| async move {
            send_player_transactions(&st, &player);
            Ok(1)
        },
    )))
    .then(
        CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
            .suggest(suggest_players)
            .execute(cmd_fn(
                Arc::clone(&state),
                |st, sender, server, args| async move {
                    require_perm(&sender, st.app.perms, "balance.others").await?;
                    let loc = sender_locale(&st.app, &sender);
                    let target_raw = get_arg_str(&args, "player").unwrap_or_default();
                    let Some((uuid, name)) = resolve_target(&st, &server, &target_raw).await else {
                        let msg = st
                            .app
                            .i18n
                            .tr(&loc, "error.player_not_found", &[("player", &target_raw)]);
                        send_reply(&sender, st.app.prefix().legacy(&msg));
                        return Ok(0);
                    };
                    match st.ledger.balance(uuid).await {
                        Ok(bal) => {
                            let bal_s = st.ledger.format_money(bal);
                            let msg = st.app.i18n.tr(
                                &loc,
                                "cmd.balance.other",
                                &[("player", &name), ("balance", &bal_s)],
                            );
                            send_reply(&sender, st.app.prefix().legacy(&msg));
                        }
                        Err(err) => {
                            let msg = st
                                .app
                                .i18n
                                .tr(&loc, "error.ledger", &[("reason", &err.to_string())]);
                            send_reply(&sender, st.app.prefix().legacy(&msg));
                        }
                    }
                    Ok(1)
                },
            )),
    );
    state.app.register_command(context, cmd, "balance").await;
}

async fn register_transactions_cmd(context: &Context, state: Arc<EcoState>) {
    let cmd = Command::new(
        &[
            "transactions".into(),
            "tx".into(),
            "balhistory".into(),
        ],
        "View your recent economy transactions",
    )
    .execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("transactions"),
        |st, player, _server, _args| async move {
            send_player_transactions(&st, &player);
            Ok(1)
        },
    ));
    state.app.register_command(context, cmd, "transactions").await;
}

fn send_player_transactions(st: &EcoState, player: &Player) {
    let uuid = ExaUuid::from_wit(player.get_id());
    let loc = st.app.player_langs.resolve_for_player(player);
    let theme = st.app.kit.current_theme();
    let recs = st.ledger.recent_history(uuid, 10);
    let now = unix_timestamp_secs();

    player.send_system_message(theme.divider(), false);
    let hdr = st.app.i18n.tr(&loc, "cmd.tx.header", &[]);
    st.app.prefix().send(player, &hdr);
    if recs.is_empty() {
        let empty = st.app.i18n.tr(&loc, "cmd.tx.empty", &[]);
        player.send_system_message(legacy(&format!("  {empty}")), false);
    } else {
        for r in recs {
            let amt = st.ledger.format_currency(Some(&r.currency), r.amount);
            let ago = format_time_ago(r.ts, now);
            let line = st.app.i18n.tr(
                &loc,
                "cmd.tx.row",
                &[
                    ("id", &r.tx_id.to_string()),
                    ("kind", &r.kind),
                    ("amount", &amt),
                    ("reason", &r.reason),
                    ("ago", &ago),
                ],
            );
            player.send_system_message(legacy(&line), false);
        }
    }
    player.send_system_message(theme.divider(), false);
}

#[derive(Clone)]
struct CurrencySuggest(Arc<EconomyLedger>);

impl CommandSuggestionHandler for CurrencySuggest {
    async fn suggest(
        &self,
        _sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let pfx = request.remaining.trim().to_ascii_lowercase();
        let values = self
            .0
            .list_currencies()
            .into_iter()
            .map(|(id, _, _)| id)
            .filter(|id| id.to_ascii_lowercase().starts_with(&pfx))
            .map(|value| CommandSuggestion {
                value,
                tooltip: None,
            })
            .collect();
        CommandSuggestions {
            start: request.start,
            length: request.remaining.len() as u32,
            values,
        }
    }
}

async fn register_currencies_cmd(
    context: &Context,
    state: Arc<EcoState>,
    suggest_players: ExaPlayerSuggest,
) {
    let suggest_cur = CurrencySuggest(Arc::clone(&state.ledger));

    let cmd = Command::new(
        &["currencies".into(), "cur".into(), "currency".into()],
        "View and manage multi-currency balances",
    )
    .execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("currencies"),
        |st, player, _server, _args| async move {
            let uuid = ExaUuid::from_wit(player.get_id());
            let loc = st.app.player_langs.resolve_for_player(&player);
            let theme = st.app.kit.current_theme();
            player.send_system_message(theme.divider(), false);
            let hdr = st.app.i18n.tr(&loc, "cmd.cur.list_header", &[]);
            st.app.prefix().send(&player, &hdr);
            for (id, cfg, _) in st.ledger.list_currencies() {
                if let Ok(bal) = st.ledger.balance_currency(uuid, Some(&id)).await {
                    let bal_s = cfg.format_amount(bal);
                    let line = st.app.i18n.tr(
                        &loc,
                        "cmd.cur.list_row",
                        &[("id", &id), ("name", &cfg.symbol), ("balance", &bal_s)],
                    );
                    player.send_system_message(legacy(&line), false);
                }
            }
            player.send_system_message(theme.divider(), false);
            Ok(1)
        },
    ))
    .then(
        CommandNode::literal("bal").then(
            CommandNode::argument("currency", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_cur.clone())
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("currencies"),
                    |st, player, _server, args| async move {
                        let uuid = ExaUuid::from_wit(player.get_id());
                        let loc = st.app.player_langs.resolve_for_player(&player);
                        let raw_cur = get_arg_str(&args, "currency").unwrap_or_default();
                        let Some((cur_id, cfg, _)) = st.ledger.resolve_currency(Some(&raw_cur))
                        else {
                            let msg = st.app.i18n.tr(
                                &loc,
                                "error.unknown_currency",
                                &[("currency", &raw_cur)],
                            );
                            st.app.prefix().send(&player, &msg);
                            return Ok(0);
                        };
                        match st.ledger.balance_currency(uuid, Some(&cur_id)).await {
                            Ok(bal) => {
                                let bal_s = cfg.format_amount(bal);
                                let msg = st.app.i18n.tr(
                                    &loc,
                                    "cmd.cur.bal_self",
                                    &[("currency", &cur_id), ("balance", &bal_s)],
                                );
                                st.app.prefix().send(&player, &msg);
                            }
                            Err(err) => send_ledger_err_player(&st, &player, &loc, &err),
                        }
                        Ok(1)
                    },
                ))
                .then(
                    CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                        .suggest(suggest_players.clone())
                        .execute(cmd_fn(
                            Arc::clone(&state),
                            |st, sender, server, args| async move {
                                require_perm(&sender, st.app.perms, "balance.others").await?;
                                let loc = sender_locale(&st.app, &sender);
                                let raw_cur = get_arg_str(&args, "currency").unwrap_or_default();
                                let Some((cur_id, cfg, _)) =
                                    st.ledger.resolve_currency(Some(&raw_cur))
                                else {
                                    let msg = st.app.i18n.tr(
                                        &loc,
                                        "error.unknown_currency",
                                        &[("currency", &raw_cur)],
                                    );
                                    send_reply(&sender, st.app.prefix().legacy(&msg));
                                    return Ok(0);
                                };
                                let target_raw = get_arg_str(&args, "player").unwrap_or_default();
                                let Some((uuid, name)) =
                                    resolve_target(&st, &server, &target_raw).await
                                else {
                                    let msg = st.app.i18n.tr(
                                        &loc,
                                        "error.player_not_found",
                                        &[("player", &target_raw)],
                                    );
                                    send_reply(&sender, st.app.prefix().legacy(&msg));
                                    return Ok(0);
                                };
                                match st.ledger.balance_currency(uuid, Some(&cur_id)).await {
                                    Ok(bal) => {
                                        let bal_s = cfg.format_amount(bal);
                                        let msg = st.app.i18n.tr(
                                            &loc,
                                            "cmd.cur.bal_other",
                                            &[
                                                ("player", &name),
                                                ("currency", &cur_id),
                                                ("balance", &bal_s),
                                            ],
                                        );
                                        send_reply(&sender, st.app.prefix().legacy(&msg));
                                    }
                                    Err(err) => {
                                        let msg = st.app.i18n.tr(
                                            &loc,
                                            "error.ledger",
                                            &[("reason", &err.to_string())],
                                        );
                                        send_reply(&sender, st.app.prefix().legacy(&msg));
                                    }
                                }
                                Ok(1)
                            },
                        )),
                ),
        ),
    )
    .then(
        CommandNode::literal("pay").then(
            CommandNode::argument("currency", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_cur.clone())
                .then(
                    CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                        .suggest(suggest_players.clone())
                        .then(
                            CommandNode::argument(
                                "amount",
                                &ArgumentType::String(StringType::SingleWord),
                            )
                            .suggest(QuickAmountSuggest)
                            .execute(state.app.kit.player_cmd(
                                Arc::clone(&state),
                                Some("pay"),
                                |st, player, server, args| async move {
                                    let loc = st.app.player_langs.resolve_for_player(&player);
                                    let raw_cur = get_arg_str(&args, "currency").unwrap_or_default();
                                    let Some((cur_id, cfg, _)) =
                                        st.ledger.resolve_currency(Some(&raw_cur))
                                    else {
                                        let msg = st.app.i18n.tr(
                                            &loc,
                                            "error.unknown_currency",
                                            &[("currency", &raw_cur)],
                                        );
                                        st.app.prefix().send(&player, &msg);
                                        return Ok(0);
                                    };
                                    let target_raw =
                                        get_arg_str(&args, "player").unwrap_or_default();
                                    let Some((to_uuid, to_name)) =
                                        resolve_target(&st, &server, &target_raw).await
                                    else {
                                        let msg = st.app.i18n.tr(
                                            &loc,
                                            "error.player_not_found",
                                            &[("player", &target_raw)],
                                        );
                                        st.app.prefix().send(&player, &msg);
                                        return Ok(0);
                                    };
                                    let raw_amt = get_arg_str(&args, "amount").unwrap_or_default();
                                    let Some(amount) = cfg.parse_amount(&raw_amt) else {
                                        let msg =
                                            st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                                        st.app.prefix().send(&player, &msg);
                                        return Ok(0);
                                    };
                                    let from_uuid = ExaUuid::from_wit(player.get_id());
                                    let from_name = player.get_name();
                                    if from_uuid == to_uuid {
                                        let msg = st.app.i18n.tr(&loc, "cmd.pay.self", &[]);
                                        st.app.prefix().send(&player, &msg);
                                        return Ok(0);
                                    }
                                    let tax_pct = if player
                                        .has_permission(st.app.perms.node("tax.exempt"))
                                        .await
                                    {
                                        0.0
                                    } else {
                                        st.app.config.read(|c| c.ledger.pay_tax_percent)
                                    };
                                    match st
                                        .ledger
                                        .transfer_currency(
                                            from_uuid,
                                            to_uuid,
                                            Some(&cur_id),
                                            amount,
                                            tax_pct,
                                            true,
                                            format!("cur pay {cur_id} {from_name} -> {to_name}"),
                                        )
                                        .await
                                    {
                                        Ok(r) => {
                                            let gross_s = cfg.format_amount(r.gross);
                                            let net_s = cfg.format_amount(r.net);
                                            let fee_s = cfg.format_amount(r.fee);
                                            let msg = if r.fee.is_positive() {
                                                st.app.i18n.tr(
                                                    &loc,
                                                    "cmd.pay.sent_tax",
                                                    &[
                                                        ("player", &to_name),
                                                        ("amount", &gross_s),
                                                        ("tax", &fee_s),
                                                    ],
                                                )
                                            } else {
                                                st.app.i18n.tr(
                                                    &loc,
                                                    "cmd.pay.sent",
                                                    &[("player", &to_name), ("amount", &gross_s)],
                                                )
                                            };
                                            st.app.prefix().send(&player, &msg);
                                            if let Some(tp) =
                                                server.get_player_by_uuid(to_uuid.to_wit())
                                            {
                                                let t_loc =
                                                    st.app.player_langs.resolve_for_player(&tp);
                                                let t_msg = st.app.i18n.tr(
                                                    &t_loc,
                                                    "cmd.pay.received",
                                                    &[
                                                        ("player", &from_name),
                                                        ("amount", &net_s),
                                                    ],
                                                );
                                                st.app.prefix().send(&tp, &t_msg);
                                            }
                                        }
                                        Err(err) => {
                                            send_ledger_err_player(&st, &player, &loc, &err);
                                        }
                                    }
                                    Ok(1)
                                },
                            )),
                        ),
                ),
        ),
    )
    .then(
        CommandNode::literal("give").then(
            CommandNode::argument("currency", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_cur.clone())
                .then(
                    CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                        .suggest(suggest_players.clone())
                        .then(
                            CommandNode::argument(
                                "amount",
                                &ArgumentType::String(StringType::SingleWord),
                            )
                            .suggest(QuickAmountSuggest)
                            .execute(cmd_fn(
                                Arc::clone(&state),
                                |st, sender, server, args| async move {
                                    require_perm(&sender, st.app.perms, "admin").await?;
                                    admin_mutate_currency(
                                        &st,
                                        &sender,
                                        &server,
                                        &args,
                                        AdminBalanceOp::Give,
                                    )
                                    .await
                                },
                            )),
                        ),
                ),
        ),
    )
    .then(
        CommandNode::literal("take").then(
            CommandNode::argument("currency", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_cur.clone())
                .then(
                    CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                        .suggest(suggest_players.clone())
                        .then(
                            CommandNode::argument(
                                "amount",
                                &ArgumentType::String(StringType::SingleWord),
                            )
                            .suggest(QuickAmountSuggest)
                            .execute(cmd_fn(
                                Arc::clone(&state),
                                |st, sender, server, args| async move {
                                    require_perm(&sender, st.app.perms, "admin").await?;
                                    admin_mutate_currency(
                                        &st,
                                        &sender,
                                        &server,
                                        &args,
                                        AdminBalanceOp::Take,
                                    )
                                    .await
                                },
                            )),
                        ),
                ),
        ),
    )
    .then(
        CommandNode::literal("set").then(
            CommandNode::argument("currency", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_cur)
                .then(
                    CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                        .suggest(suggest_players)
                        .then(
                            CommandNode::argument(
                                "amount",
                                &ArgumentType::String(StringType::SingleWord),
                            )
                            .suggest(QuickAmountSuggest)
                            .execute(cmd_fn(
                                Arc::clone(&state),
                                |st, sender, server, args| async move {
                                    require_perm(&sender, st.app.perms, "admin").await?;
                                    admin_mutate_currency(
                                        &st,
                                        &sender,
                                        &server,
                                        &args,
                                        AdminBalanceOp::Set,
                                    )
                                    .await
                                },
                            )),
                        ),
                ),
        ),
    );
    state.app.register_command(context, cmd, "currencies").await;
}

async fn admin_mutate_currency(
    st: &EcoState,
    sender: &CommandSender,
    server: &Server,
    args: &ConsumedArgs,
    op: AdminBalanceOp,
) -> Result<i32, CommandError> {
    let loc = sender_locale(&st.app, sender);
    let raw_cur = get_arg_str(args, "currency").unwrap_or_default();
    let Some((cur_id, cfg, _)) = st.ledger.resolve_currency(Some(&raw_cur)) else {
        let msg = st
            .app
            .i18n
            .tr(&loc, "error.unknown_currency", &[("currency", &raw_cur)]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    };
    let target_raw = get_arg_str(args, "player").unwrap_or_default();
    let Some((uuid, name)) = resolve_target(st, server, &target_raw).await else {
        let msg = st
            .app
            .i18n
            .tr(&loc, "error.player_not_found", &[("player", &target_raw)]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    };
    let raw_amt = get_arg_str(args, "amount").unwrap_or_default();
    let Some(amount) = cfg.parse_amount(&raw_amt) else {
        let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    };

    let res = match op {
        AdminBalanceOp::Give => {
            st.ledger
                .deposit_currency(uuid, Some(&cur_id), amount, "admin cur give", None, true)
                .await
        }
        AdminBalanceOp::Take => {
            st.ledger
                .withdraw_currency(uuid, Some(&cur_id), amount, "admin cur take", None, true)
                .await
        }
        AdminBalanceOp::Set | AdminBalanceOp::Reset => {
            st.ledger
                .set_balance_currency(uuid, Some(&cur_id), amount, "admin cur set")
                .await
        }
    };

    match res {
        Ok(receipt) => {
            let amt_s = cfg.format_amount(amount);
            let bal_s = cfg.format_amount(receipt.new_balance);
            let key = match op {
                AdminBalanceOp::Give => "cmd.eco.give",
                AdminBalanceOp::Take => "cmd.eco.take",
                AdminBalanceOp::Set | AdminBalanceOp::Reset => "cmd.eco.set",
            };
            let msg = st.app.i18n.tr(
                &loc,
                key,
                &[("player", &name), ("amount", &amt_s), ("balance", &bal_s)],
            );
            send_reply(sender, st.app.prefix().legacy(&msg));
        }
        Err(err) => {
            let msg = st
                .app
                .i18n
                .tr(&loc, "error.ledger", &[("reason", &err.to_string())]);
            send_reply(sender, st.app.prefix().legacy(&msg));
        }
    }
    Ok(1)
}

async fn register_banknote_cmds(context: &Context, state: Arc<EcoState>) {
    let withdraw_cmd = Command::new(
        &["withdraw".into(), "banknote".into()],
        "Withdraw money into a physical banknote",
    )
    .then(
        CommandNode::argument("amount", &ArgumentType::String(StringType::SingleWord))
            .suggest(QuickAmountSuggest)
            .execute(state.app.kit.player_cmd(
                Arc::clone(&state),
                Some("withdraw"),
                |st, player, _server, args| async move {
                    let loc = st.app.player_langs.resolve_for_player(&player);
                    let raw = get_arg_str(&args, "amount").unwrap_or_default();
                    let Some(amount) = st.ledger.parse_money(&raw) else {
                        let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                        st.app.prefix().send(&player, &msg);
                        return Ok(0);
                    };
                    match st.banknotes.issue_note(&player, amount, &loc).await {
                        Ok(out) => {
                            let amt_s = st.ledger.format_money(out.amount);
                            let id_s = out.note_id.to_string();
                            let key = if out.delivered_to_mail {
                                "banknote.issued_mail"
                            } else {
                                "banknote.issued"
                            };
                            let msg = st
                                .app
                                .i18n
                                .tr(&loc, key, &[("amount", &amt_s), ("id", &id_s)]);
                            st.app.prefix().send(&player, &msg);
                        }
                        Err(BanknoteError::InvalidAmount) => {
                            let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                            st.app.prefix().send(&player, &msg);
                        }
                        Err(BanknoteError::AmountOutOfRange { min, max }) => {
                            let min_s = st.ledger.format_money(min);
                            let max_s = st.ledger.format_money(max);
                            let msg = st.app.i18n.tr(
                                &loc,
                                "banknote.err.range",
                                &[("min", &min_s), ("max", &max_s)],
                            );
                            st.app.prefix().send(&player, &msg);
                        }
                        Err(BanknoteError::Ledger(err)) => {
                            send_ledger_err_player(&st, &player, &loc, &err);
                        }
                        Err(BanknoteError::Internal(reason)) => {
                            let msg =
                                st.app.i18n.tr(&loc, "error.ledger", &[("reason", &reason)]);
                            st.app.prefix().send(&player, &msg);
                        }
                    }
                    Ok(1)
                },
            )),
    );
    state
        .app
        .register_command(context, withdraw_cmd, "withdraw")
        .await;

    let redeem_cmd = Command::new(&["redeem".into()], "Redeem the physical banknote in hand")
        .execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            Some("withdraw"),
            |st, player, _server, _args| async move {
                handle_redeem_banknote(&st, &player).await;
                Ok(1)
            },
        ));
    state
        .app
        .register_command(context, redeem_cmd, "withdraw")
        .await;
}

/// Обналичивает физическую банкноту в основной руке игрока и отправляет локализованный ответ.
/// Используется как командой `/redeem`, так и обработчиком ПКМ (`BanknoteInteractHandler`).
pub async fn handle_redeem_banknote(st: &EcoState, player: &Player) {
    let loc = st.app.player_langs.resolve_for_player(player);
    match st.banknotes.redeem_main_hand(player).await {
        RedeemOutcome::NotABanknote => {
            let msg = st.app.i18n.tr(&loc, "banknote.err.not_a_note", &[]);
            st.app.prefix().send(player, &msg);
        }
        RedeemOutcome::Busy => {
            let msg = st.app.i18n.tr(&loc, "banknote.err.busy", &[]);
            st.app.prefix().send(player, &msg);
        }
        RedeemOutcome::InvalidOrUsed => {
            let msg = st.app.i18n.tr(&loc, "banknote.err.invalid", &[]);
            st.app.prefix().send(player, &msg);
        }
        RedeemOutcome::Redeemed {
            amount,
            currency,
            issuer_name,
            new_balance,
        } => {
            let amt_s = st.ledger.format_currency(Some(&currency), amount);
            let bal_s = st.ledger.format_currency(Some(&currency), new_balance);
            let msg = st.app.i18n.tr(
                &loc,
                "banknote.redeemed",
                &[
                    ("amount", &amt_s),
                    ("issuer", &issuer_name),
                    ("balance", &bal_s),
                ],
            );
            st.app.prefix().send(player, &msg);
        }
        RedeemOutcome::SentToMailbox { amount, currency } => {
            let amt_s = st.ledger.format_currency(Some(&currency), amount);
            let msg = st
                .app
                .i18n
                .tr(&loc, "banknote.redeemed_mail", &[("amount", &amt_s)]);
            st.app.prefix().send(player, &msg);
        }
        RedeemOutcome::LedgerFailed(err) => send_ledger_err_player(st, player, &loc, &err),
    }
}

async fn register_pay_cmd(
    context: &Context,
    state: Arc<EcoState>,
    suggest_players: ExaPlayerSuggest,
) {
    let cmd = Command::new(&["pay".into()], "Transfer currency to another player")
        .then(CommandNode::literal("toggle").execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            Some("pay"),
            |st, player, _server, _args| async move {
                let uuid = ExaUuid::from_wit(player.get_id());
                let loc = st.app.player_langs.resolve_for_player(&player);
                match st.ledger.toggle_pay(uuid) {
                    Ok(enabled) => {
                        let key = if enabled {
                            "cmd.pay.toggle_on"
                        } else {
                            "cmd.pay.toggle_off"
                        };
                        let msg = st.app.i18n.tr(&loc, key, &[]);
                        st.app.prefix().send(&player, &msg);
                    }
                    Err(err) => send_ledger_err_player(&st, &player, &loc, &err),
                }
                Ok(1)
            },
        )))
        .then(CommandNode::literal("confirm").execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            Some("pay"),
            |st, player, server, _args| async move {
                let uuid = ExaUuid::from_wit(player.get_id());
                let loc = st.app.player_langs.resolve_for_player(&player);
                let Some(pending) = st.pending_pay.take_valid(&uuid) else {
                    let msg = st.app.i18n.tr(&loc, "cmd.pay.no_pending", &[]);
                    st.app.prefix().send(&player, &msg);
                    return Ok(0);
                };
                execute_pay(&st, &server, &player, pending.target_uuid, &pending.target_name, pending.amount)
                    .await;
                Ok(1)
            },
        )))
        .then(
            CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_players)
                .then(
                    CommandNode::argument("amount", &ArgumentType::String(StringType::SingleWord))
                        .suggest(QuickAmountSuggest)
                        .execute(state.app.kit.player_cmd(
                            Arc::clone(&state),
                            Some("pay"),
                            |st, player, server, args| async move {
                                let loc = st.app.player_langs.resolve_for_player(&player);
                                let target_raw = get_arg_str(&args, "player").unwrap_or_default();
                                let amount_raw = get_arg_str(&args, "amount").unwrap_or_default();

                                let Some((to_uuid, to_name)) =
                                    resolve_target(&st, &server, &target_raw).await
                                else {
                                    let msg = st.app.i18n.tr(
                                        &loc,
                                        "error.player_not_found",
                                        &[("player", &target_raw)],
                                    );
                                    st.app.prefix().send(&player, &msg);
                                    return Ok(0);
                                };

                                let Some(amount) = st.ledger.parse_money(&amount_raw) else {
                                    let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                                    st.app.prefix().send(&player, &msg);
                                    return Ok(0);
                                };

                                let (min_pay, confirm_thr) = st.app.config.read(|c| {
                                    let cur = &c.ledger.currency;
                                    (
                                        cur.parse_amount(&c.ledger.pay_min_amount)
                                            .unwrap_or(Money::from_minor(1)),
                                        cur.parse_amount(&c.ledger.pay_confirm_threshold)
                                            .unwrap_or(Money::from_minor(1_000_000)),
                                    )
                                });

                                if amount < min_pay || !amount.is_positive() {
                                    let min_s = st.ledger.format_money(min_pay);
                                    let msg = st.app.i18n.tr(
                                        &loc,
                                        "cmd.pay.min_amount",
                                        &[("amount", &min_s)],
                                    );
                                    st.app.prefix().send(&player, &msg);
                                    return Ok(0);
                                }

                                let from_uuid = ExaUuid::from_wit(player.get_id());
                                if from_uuid == to_uuid {
                                    let msg = st.app.i18n.tr(&loc, "cmd.pay.self", &[]);
                                    st.app.prefix().send(&player, &msg);
                                    return Ok(0);
                                }

                                if confirm_thr.is_positive() && amount >= confirm_thr {
                                    st.pending_pay.insert_ttl(
                                        from_uuid,
                                        PendingPay {
                                            target_uuid: to_uuid,
                                            target_name: to_name.clone(),
                                            amount,
                                        },
                                        Duration::from_secs(30),
                                    );
                                    let amt_s = st.ledger.format_money(amount);
                                    let warn = st.app.i18n.tr(
                                        &loc,
                                        "cmd.pay.confirm_prompt",
                                        &[("player", &to_name), ("amount", &amt_s)],
                                    );
                                    let btn = st.app.i18n.tr(&loc, "cmd.pay.confirm_btn", &[]);
                                    let comp = st
                                        .app
                                        .prefix()
                                        .legacy(&warn)
                                        .add_child(legacy(" "))
                                        .add_child(clickable_command(
                                            &btn,
                                            "/pay confirm",
                                            false,
                                            None,
                                        ));
                                    player.send_system_message(comp, false);
                                    return Ok(1);
                                }

                                execute_pay(&st, &server, &player, to_uuid, &to_name, amount).await;
                                Ok(1)
                            },
                        )),
                ),
        );
    state.app.register_command(context, cmd, "pay").await;
}

async fn execute_pay(
    st: &EcoState,
    server: &Server,
    from: &Player,
    to_uuid: ExaUuid,
    to_name: &str,
    amount: Money,
) {
    let from_uuid = ExaUuid::from_wit(from.get_id());
    let from_name = from.get_name();
    let loc = st.app.player_langs.resolve_for_player(from);

    let cooldown_secs = st.app.config.read(|c| c.ledger.pay_cooldown_secs);
    let is_admin = from.has_permission(st.app.perms.node("admin")).await;
    if cooldown_secs > 0
        && !is_admin
        && let Some(rem) = st.pay_cooldowns.remaining(&from_uuid)
    {
        let secs = rem.as_secs().max(1).to_string();
        let msg = st
            .app
            .i18n
            .tr(&loc, "cmd.pay.cooldown", &[("seconds", &secs)]);
        st.app.prefix().send(from, &msg);
        return;
    }

    let tax_pct = if from
        .has_permission(st.app.perms.node("tax.exempt"))
        .await
    {
        0.0
    } else {
        st.app.config.read(|c| c.ledger.pay_tax_percent)
    };

    match st
        .ledger
        .transfer_with_fee(
            from_uuid,
            to_uuid,
            amount,
            tax_pct,
            true,
            format!("pay {from_name} -> {to_name}"),
        )
        .await
    {
        Ok(r) => {
            if cooldown_secs > 0 && !is_admin {
                st.pay_cooldowns
                    .set(from_uuid, Duration::from_secs(cooldown_secs));
            }
            let gross_s = st.ledger.format_money(r.gross);
            let net_s = st.ledger.format_money(r.net);
            let fee_s = st.ledger.format_money(r.fee);
            let msg = if r.fee.is_positive() {
                st.app.i18n.tr(
                    &loc,
                    "cmd.pay.sent_tax",
                    &[("player", to_name), ("amount", &gross_s), ("tax", &fee_s)],
                )
            } else {
                st.app.i18n.tr(
                    &loc,
                    "cmd.pay.sent",
                    &[("player", to_name), ("amount", &gross_s)],
                )
            };
            st.app.prefix().send(from, &msg);

            if let Some(target_p) = server.get_player_by_uuid(to_uuid.to_wit()) {
                let t_loc = st.app.player_langs.resolve_for_player(&target_p);
                let t_msg = st.app.i18n.tr(
                    &t_loc,
                    "cmd.pay.received",
                    &[("player", &from_name), ("amount", &net_s)],
                );
                st.app.prefix().send(&target_p, &t_msg);
            }
        }
        Err(err) => send_ledger_err_player(st, from, &loc, &err),
    }
}

async fn register_baltop_cmd(context: &Context, state: Arc<EcoState>) {
    let cmd = Command::new(
        &["baltop".into(), "balancetop".into()],
        "View richest players leaderboard",
    )
    .execute(cmd_fn(
        Arc::clone(&state),
        |st, sender, _server, _args| async move {
            require_perm(&sender, st.app.perms, "baltop").await?;
            send_baltop_page(&st, &sender, 1);
            Ok(1)
        },
    ))
    .then(
        CommandNode::argument("page", &ArgumentType::Integer((Some(1), Some(10_000)))).execute(
            cmd_fn(Arc::clone(&state), |st, sender, _server, args| async move {
                require_perm(&sender, st.app.perms, "baltop").await?;
                let page = get_arg_i64(&args, "page").unwrap_or(1).max(1) as usize;
                send_baltop_page(&st, &sender, page);
                Ok(1)
            }),
        ),
    );
    state.app.register_command(context, cmd, "baltop").await;
}

fn send_baltop_page(st: &EcoState, sender: &CommandSender, page_1based: usize) {
    let loc = sender_locale(&st.app, sender);
    let theme = st.app.kit.current_theme();

    if st.ledger.backend_name() != "internal" {
        let msg = st.app.i18n.tr(&loc, "cmd.baltop.unavailable", &[]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return;
    }

    let per_page = 10usize;
    let page_0 = page_1based.saturating_sub(1);
    let (mut rows, total) = st.ledger.top_page(page_0, per_page);
    let pag = Pagination::new(page_0, per_page, total);
    if rows.is_empty() && total > 0 && pag.clamped_page() != page_0 {
        rows = st.ledger.top_page(pag.clamped_page(), per_page).0;
    }

    let total_supply = Money::from_minor(
        st.ledger
            .total_supply()
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
    );
    let supply_s = st.ledger.format_money(total_supply);

    send_reply(sender, theme.divider());
    let header = st.app.i18n.tr(
        &loc,
        "cmd.baltop.header",
        &[
            ("page", &(pag.clamped_page() + 1).to_string()),
            ("pages", &pag.total_pages().to_string()),
            ("supply", &supply_s),
        ],
    );
    send_reply(sender, st.app.prefix().legacy(&header));

    if rows.is_empty() {
        let empty = st.app.i18n.tr(&loc, "cmd.baltop.empty", &[]);
        send_reply(sender, legacy(&format!("  {empty}")));
    } else {
        let start_rank = pag.clamped_page() * per_page;
        for (i, (uuid, money)) in rows.into_iter().enumerate() {
            let rank = (start_rank + i + 1).to_string();
            let name = st
                .name_cache
                .name_by_uuid(uuid)
                .unwrap_or_else(|| uuid.to_string());
            let bal_s = st.ledger.format_money(money);
            let line = st.app.i18n.tr(
                &loc,
                "cmd.baltop.row",
                &[("rank", &rank), ("player", &name), ("balance", &bal_s)],
            );
            send_reply(sender, legacy(&line));
        }
    }

    if let Some(player) = sender.as_player()
        && let Some((my_rank, my_bal)) = st.ledger.rank_of(ExaUuid::from_wit(player.get_id()))
    {
        let rank_s = my_rank.to_string();
        let bal_s = st.ledger.format_money(my_bal);
        let self_line = st.app.i18n.tr(
            &loc,
            "cmd.baltop.self_rank",
            &[("rank", &rank_s), ("balance", &bal_s)],
        );
        send_reply(sender, legacy(&format!("  {self_line}")));
    }

    if pag.has_prev() || pag.has_next() {
        let mut nav = legacy("  ");
        if pag.has_prev() {
            let prev_p = pag.clamped_page();
            let prev_lbl = st.app.i18n.tr(&loc, "cmd.baltop.btn_prev", &[]);
            let prev_hover = st
                .app
                .i18n
                .tr(&loc, "cmd.baltop.hover_page", &[("page", &prev_p.to_string())]);
            nav = nav.add_child(clickable_command(
                &prev_lbl,
                &format!("/baltop {prev_p}"),
                false,
                Some(&prev_hover),
            ));
        }
        if pag.has_prev() && pag.has_next() {
            nav = nav.add_child(legacy("  &8|  "));
        }
        if pag.has_next() {
            let next_p = pag.clamped_page() + 2;
            let next_lbl = st.app.i18n.tr(&loc, "cmd.baltop.btn_next", &[]);
            let next_hover = st
                .app
                .i18n
                .tr(&loc, "cmd.baltop.hover_page", &[("page", &next_p.to_string())]);
            nav = nav.add_child(clickable_command(
                &next_lbl,
                &format!("/baltop {next_p}"),
                false,
                Some(&next_hover),
            ));
        }
        send_reply(sender, nav);
    }

    send_reply(sender, theme.divider());
}

async fn register_eco_admin_cmd(
    context: &Context,
    state: Arc<EcoState>,
    suggest_players: ExaPlayerSuggest,
) {
    let cmd = Command::new(&["eco".into()], "Economy administration")
        .then(
            CommandNode::literal("give").then(
                CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                    .suggest(suggest_players.clone())
                    .then(
                        CommandNode::argument("amount", &ArgumentType::String(StringType::SingleWord))
                            .suggest(QuickAmountSuggest)
                            .execute(cmd_fn(Arc::clone(&state), |st, sender, server, args| async move {
                                require_perm(&sender, st.app.perms, "admin").await?;
                                admin_mutate_balance(&st, &sender, &server, &args, AdminBalanceOp::Give)
                                    .await
                            })),
                    ),
            ),
        )
        .then(
            CommandNode::literal("giveall").then(
                CommandNode::argument("amount", &ArgumentType::String(StringType::SingleWord))
                    .suggest(QuickAmountSuggest)
                    .execute(cmd_fn(Arc::clone(&state), |st, sender, server, args| async move {
                        require_perm(&sender, st.app.perms, "admin").await?;
                        admin_give_all(&st, &sender, &server, &args).await
                    })),
            ),
        )
        .then(
            CommandNode::literal("take").then(
                CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                    .suggest(suggest_players.clone())
                    .then(
                        CommandNode::argument("amount", &ArgumentType::String(StringType::SingleWord))
                            .suggest(QuickAmountSuggest)
                            .execute(cmd_fn(Arc::clone(&state), |st, sender, server, args| async move {
                                require_perm(&sender, st.app.perms, "admin").await?;
                                admin_mutate_balance(&st, &sender, &server, &args, AdminBalanceOp::Take)
                                    .await
                            })),
                    ),
            ),
        )
        .then(
            CommandNode::literal("set").then(
                CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                    .suggest(suggest_players.clone())
                    .then(
                        CommandNode::argument("amount", &ArgumentType::String(StringType::SingleWord))
                            .suggest(QuickAmountSuggest)
                            .execute(cmd_fn(Arc::clone(&state), |st, sender, server, args| async move {
                                require_perm(&sender, st.app.perms, "admin").await?;
                                admin_mutate_balance(&st, &sender, &server, &args, AdminBalanceOp::Set)
                                    .await
                            })),
                    ),
            ),
        )
        .then(
            CommandNode::literal("reset").then(
                CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                    .suggest(suggest_players.clone())
                    .execute(cmd_fn(Arc::clone(&state), |st, sender, server, args| async move {
                        require_perm(&sender, st.app.perms, "admin").await?;
                        admin_mutate_balance(&st, &sender, &server, &args, AdminBalanceOp::Reset)
                            .await
                    })),
            ),
        )
        .then(
            CommandNode::literal("freeze").then(
                CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                    .suggest(suggest_players.clone())
                    .execute(cmd_fn(Arc::clone(&state), |st, sender, server, args| async move {
                        require_perm(&sender, st.app.perms, "admin").await?;
                        admin_set_frozen(&st, &sender, &server, &args, true).await
                    })),
            ),
        )
        .then(
            CommandNode::literal("unfreeze").then(
                CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                    .suggest(suggest_players.clone())
                    .execute(cmd_fn(Arc::clone(&state), |st, sender, server, args| async move {
                        require_perm(&sender, st.app.perms, "admin").await?;
                        admin_set_frozen(&st, &sender, &server, &args, false).await
                    })),
            ),
        )
        .then(
            CommandNode::literal("history").then(
                CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                    .suggest(suggest_players)
                    .execute(cmd_fn(Arc::clone(&state), |st, sender, server, args| async move {
                        require_perm(&sender, st.app.perms, "admin").await?;
                        let loc = sender_locale(&st.app, &sender);
                        let target_raw = get_arg_str(&args, "player").unwrap_or_default();
                        let Some((uuid, name)) = resolve_target(&st, &server, &target_raw).await else {
                            let msg = st.app.i18n.tr(
                                &loc,
                                "error.player_not_found",
                                &[("player", &target_raw)],
                            );
                            send_reply(&sender, st.app.prefix().legacy(&msg));
                            return Ok(0);
                        };
                        let recs = st.ledger.recent_history(uuid, 10);
                        let hdr = st
                            .app
                            .i18n
                            .tr(&loc, "cmd.eco.history_header", &[("player", &name)]);
                        send_reply(&sender, st.app.prefix().legacy(&hdr));
                        if recs.is_empty() {
                            let e = st.app.i18n.tr(&loc, "cmd.eco.history_empty", &[]);
                            send_reply(&sender, legacy(&format!("  {e}")));
                        } else {
                            for r in recs {
                                let amt = st.ledger.format_currency(Some(&r.currency), r.amount);
                                send_reply(
                                    &sender,
                                    legacy(&format!(
                                        "  &8#{} &e{} &7| &a{} &7— &f{}",
                                        r.tx_id, r.kind, amt, r.reason
                                    )),
                                );
                            }
                        }
                        Ok(1)
                    })),
            ),
        )
        .then(CommandNode::literal("rebuild-index").execute(cmd_fn(
            Arc::clone(&state),
            |st, sender, _server, _args| async move {
                require_perm(&sender, st.app.perms, "admin").await?;
                let loc = sender_locale(&st.app, &sender);
                match st.ledger.rebuild_baltop_index() {
                    Ok(cnt) => {
                        let msg = st.app.i18n.tr(
                            &loc,
                            "cmd.eco.rebuilt",
                            &[("count", &cnt.to_string())],
                        );
                        send_reply(&sender, st.app.prefix().legacy(&msg));
                    }
                    Err(err) => {
                        let msg = st
                            .app
                            .i18n
                            .tr(&loc, "error.ledger", &[("reason", &err.to_string())]);
                        send_reply(&sender, st.app.prefix().legacy(&msg));
                    }
                }
                Ok(1)
            },
        )))
        .then(CommandNode::literal("flush").execute(cmd_fn(
            Arc::clone(&state),
            |st, sender, _server, _args| async move {
                require_perm(&sender, st.app.perms, "admin").await?;
                let loc = sender_locale(&st.app, &sender);
                st.banknotes.flush();
                st.offline_summaries.flush();
                let _ = st.ledger.flush_all();
                let _ = st.mailbox.flush_all();
                let msg = st.app.i18n.tr(&loc, "cmd.eco.flushed", &[]);
                send_reply(&sender, st.app.prefix().legacy(&msg));
                Ok(1)
            },
        )))
        .then(CommandNode::literal("reset-prices").execute(cmd_fn(
            Arc::clone(&state),
            |st, sender, _server, _args| async move {
                require_perm(&sender, st.app.perms, "admin").await?;
                let loc = sender_locale(&st.app, &sender);
                let count = st.shop.reset_dynamic_prices();
                let msg = st.app.i18n.tr(
                    &loc,
                    "cmd.eco.prices_reset",
                    &[("count", &count.to_string())],
                );
                send_reply(&sender, st.app.prefix().legacy(&msg));
                Ok(1)
            },
        )))
        .then(
            CommandNode::literal("treasury")
                .execute(cmd_fn(
                    Arc::clone(&state),
                    |st, sender, _server, _args| async move {
                        require_perm(&sender, st.app.perms, "admin").await?;
                        send_treasury_report(&st, &sender);
                        Ok(1)
                    },
                ))
                .then(
                    CommandNode::literal("deposit").then(
                        CommandNode::argument("amount", &ArgumentType::String(StringType::SingleWord))
                            .suggest(QuickAmountSuggest)
                            .execute(cmd_fn(
                                Arc::clone(&state),
                                |st, sender, _server, args| async move {
                                    require_perm(&sender, st.app.perms, "admin").await?;
                                    let loc = sender_locale(&st.app, &sender);
                                    let raw = get_arg_str(&args, "amount").unwrap_or_default();
                                    let Some(amount) =
                                        st.ledger.parse_money(&raw).filter(|m| m.is_positive())
                                    else {
                                        let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                                        send_reply(&sender, st.app.prefix().legacy(&msg));
                                        return Ok(0);
                                    };
                                    match st.ledger.treasury_deposit(amount, "admin treasury deposit")
                                    {
                                        Ok(bal) => {
                                            let amt_s = st.ledger.format_money(amount);
                                            let bal_s = st.ledger.format_money(bal);
                                            let msg = st.app.i18n.tr(
                                                &loc,
                                                "cmd.eco.treasury.deposited",
                                                &[("amount", &amt_s), ("balance", &bal_s)],
                                            );
                                            send_reply(&sender, st.app.prefix().legacy(&msg));
                                        }
                                        Err(err) => {
                                            let msg = st.app.i18n.tr(
                                                &loc,
                                                "error.ledger",
                                                &[("reason", &err.to_string())],
                                            );
                                            send_reply(&sender, st.app.prefix().legacy(&msg));
                                        }
                                    }
                                    Ok(1)
                                },
                            )),
                    ),
                )
                .then(
                    CommandNode::literal("withdraw").then(
                        CommandNode::argument("amount", &ArgumentType::String(StringType::SingleWord))
                            .suggest(QuickAmountSuggest)
                            .execute(cmd_fn(
                                Arc::clone(&state),
                                |st, sender, _server, args| async move {
                                    require_perm(&sender, st.app.perms, "admin").await?;
                                    let loc = sender_locale(&st.app, &sender);
                                    let raw = get_arg_str(&args, "amount").unwrap_or_default();
                                    let Some(amount) =
                                        st.ledger.parse_money(&raw).filter(|m| m.is_positive())
                                    else {
                                        let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                                        send_reply(&sender, st.app.prefix().legacy(&msg));
                                        return Ok(0);
                                    };
                                    match st
                                        .ledger
                                        .treasury_withdraw(amount, "admin treasury withdraw")
                                    {
                                        Ok(bal) => {
                                            let amt_s = st.ledger.format_money(amount);
                                            let bal_s = st.ledger.format_money(bal);
                                            let msg = st.app.i18n.tr(
                                                &loc,
                                                "cmd.eco.treasury.withdrawn",
                                                &[("amount", &amt_s), ("balance", &bal_s)],
                                            );
                                            send_reply(&sender, st.app.prefix().legacy(&msg));
                                        }
                                        Err(LedgerError::InsufficientFunds { need, .. }) => {
                                            let need_s = st.ledger.format_money(need);
                                            let msg = st.app.i18n.tr(
                                                &loc,
                                                "error.insufficient_funds",
                                                &[("amount", &need_s)],
                                            );
                                            send_reply(&sender, st.app.prefix().legacy(&msg));
                                        }
                                        Err(err) => {
                                            let msg = st.app.i18n.tr(
                                                &loc,
                                                "error.ledger",
                                                &[("reason", &err.to_string())],
                                            );
                                            send_reply(&sender, st.app.prefix().legacy(&msg));
                                        }
                                    }
                                    Ok(1)
                                },
                            )),
                    ),
                )
                .then(
                    CommandNode::literal("payall").then(
                        CommandNode::argument("amount", &ArgumentType::String(StringType::SingleWord))
                            .suggest(QuickAmountSuggest)
                            .execute(cmd_fn(
                                Arc::clone(&state),
                                |st, sender, server, args| async move {
                                    require_perm(&sender, st.app.perms, "admin").await?;
                                    admin_treasury_pay_all(&st, &sender, &server, &args).await
                                },
                            )),
                    ),
                ),
        )
        .then(
            CommandNode::literal("boost")
                .then(CommandNode::literal("stop").execute(cmd_fn(
                    Arc::clone(&state),
                    |st, sender, server, _args| async move {
                        require_perm(&sender, st.app.perms, "admin").await?;
                        let loc = sender_locale(&st.app, &sender);
                        let key = if st.shop.stop_sell_boost(&server).await {
                            "cmd.eco.boost.stopped"
                        } else {
                            "cmd.eco.boost.none"
                        };
                        let msg = st.app.i18n.tr(&loc, key, &[]);
                        send_reply(&sender, st.app.prefix().legacy(&msg));
                        Ok(1)
                    },
                )))
                .then(
                    CommandNode::argument(
                        "multiplier",
                        &ArgumentType::String(StringType::SingleWord),
                    )
                    .then(
                        CommandNode::argument("minutes", &ArgumentType::Integer((Some(1), Some(1440))))
                            .execute(cmd_fn(
                                Arc::clone(&state),
                                |st, sender, server, args| async move {
                                    require_perm(&sender, st.app.perms, "admin").await?;
                                    let loc = sender_locale(&st.app, &sender);
                                    let raw_mult =
                                        get_arg_str(&args, "multiplier").unwrap_or_default();
                                    let parsed = raw_mult
                                        .trim()
                                        .trim_start_matches(['x', 'X'])
                                        .replace(',', ".")
                                        .parse::<f64>();
                                    let Ok(mult) = parsed else {
                                        let msg = st.app.i18n.tr(&loc, "cmd.eco.boost.invalid", &[]);
                                        send_reply(&sender, st.app.prefix().legacy(&msg));
                                        return Ok(0);
                                    };
                                    if !mult.is_finite() || !(1.05..=5.0).contains(&mult) {
                                        let msg = st.app.i18n.tr(&loc, "cmd.eco.boost.invalid", &[]);
                                        send_reply(&sender, st.app.prefix().legacy(&msg));
                                        return Ok(0);
                                    }
                                    let mins = get_arg_i64(&args, "minutes").unwrap_or(15).clamp(1, 1440) as u64;
                                    let boost = st
                                        .shop
                                        .start_sell_boost(&server, mult, mins.saturating_mul(60))
                                        .await;
                                    let mult_s = format!("{:.2}", boost.multiplier);
                                    let msg = st.app.i18n.tr(
                                        &loc,
                                        "cmd.eco.boost.started",
                                        &[("mult", &mult_s), ("minutes", &mins.to_string())],
                                    );
                                    send_reply(&sender, st.app.prefix().legacy(&msg));
                                    Ok(1)
                                },
                            )),
                    ),
                ),
        )
        .then(CommandNode::literal("metrics").execute(cmd_fn(
            Arc::clone(&state),
            |st, sender, _server, _args| async move {
                require_perm(&sender, st.app.perms, "admin").await?;
                send_economy_metrics(&st, &sender);
                Ok(1)
            },
        )));

    state.app.register_command(context, cmd, "admin").await;
}

fn send_treasury_report(st: &EcoState, sender: &CommandSender) {
    let loc = sender_locale(&st.app, sender);
    let theme = st.app.kit.current_theme();
    let t = st.ledger.treasury_snapshot();

    send_reply(sender, theme.divider());
    let hdr = st.app.i18n.tr(&loc, "cmd.eco.treasury.header", &[]);
    send_reply(sender, st.app.prefix().legacy(&hdr));

    let bal_s = st.ledger.format_money(t.balance);
    let col_s = st.ledger.format_money(t.total_collected);
    let sp_s = st.ledger.format_money(t.total_spent);
    let summary = st.app.i18n.tr(
        &loc,
        "cmd.eco.treasury.summary",
        &[
            ("balance", &bal_s),
            ("collected", &col_s),
            ("spent", &sp_s),
        ],
    );
    send_reply(sender, legacy(&format!("  {summary}")));

    for (src, amt) in &t.by_source {
        let amt_s = st.ledger.format_money(*amt);
        let row = st.app.i18n.tr(
            &loc,
            "cmd.eco.treasury.source",
            &[("source", src), ("amount", &amt_s)],
        );
        send_reply(sender, legacy(&format!("  {row}")));
    }
    send_reply(sender, theme.divider());
}

async fn admin_treasury_pay_all(
    st: &EcoState,
    sender: &CommandSender,
    server: &Server,
    args: &ConsumedArgs,
) -> Result<i32, CommandError> {
    let loc = sender_locale(&st.app, sender);
    let raw = get_arg_str(args, "amount").unwrap_or_default();
    let Some(amount) = st.ledger.parse_money(&raw).filter(|m| m.is_positive()) else {
        let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    };

    let players = server.get_all_players();
    if players.is_empty() {
        let msg = st.app.i18n.tr(&loc, "cmd.eco.giveall_empty", &[]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    }

    let Some(total_minor) = amount.minor().checked_mul(players.len() as i64) else {
        let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    };
    let total_cost = Money::from_minor(total_minor);

    if let Err(err) = st
        .ledger
        .treasury_withdraw(total_cost, "admin treasury payall")
    {
        let msg = match err {
            LedgerError::InsufficientFunds { need, .. } => st.app.i18n.tr(
                &loc,
                "error.insufficient_funds",
                &[("amount", &st.ledger.format_money(need))],
            ),
            other => st
                .app
                .i18n
                .tr(&loc, "error.ledger", &[("reason", &other.to_string())]),
        };
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    }

    let amt_s = st.ledger.format_money(amount);
    let mut paid = 0usize;
    let mut total_paid = Money::ZERO;
    for p in players {
        let uuid = ExaUuid::from_wit(p.get_id());
        if st
            .ledger
            .deposit_admin(uuid, amount, "treasury payall", None)
            .await
            .is_ok()
        {
            paid += 1;
            total_paid = total_paid.saturating_add(amount);
            let p_loc = st.app.player_langs.resolve_for_player(&p);
            let notice = st
                .app
                .i18n
                .tr(&p_loc, "cmd.eco.giveall_received", &[("amount", &amt_s)]);
            st.app.prefix().send(&p, &notice);
        }
    }

    // Возвращаем в казну неизрасходованную долю, если кому-то не удалось зачислить.
    if let Some(unspent) = total_cost.checked_sub(total_paid)
        && unspent.is_positive()
    {
        let _ = st
            .ledger
            .treasury_deposit(unspent, "treasury payall unspent refund");
    }

    let remaining = st.ledger.treasury_snapshot().balance;
    let total_s = st.ledger.format_money(total_paid);
    let bal_s = st.ledger.format_money(remaining);
    let summary = st.app.i18n.tr(
        &loc,
        "cmd.eco.treasury.payall_done",
        &[
            ("count", &paid.to_string()),
            ("amount", &amt_s),
            ("total", &total_s),
            ("balance", &bal_s),
        ],
    );
    send_reply(sender, st.app.prefix().legacy(&summary));
    Ok(1)
}

fn send_economy_metrics(st: &EcoState, sender: &CommandSender) {
    let loc = sender_locale(&st.app, sender);
    let theme = st.app.kit.current_theme();
    let stats = st.ledger.stats();
    let treasury = st.ledger.treasury_snapshot();
    let (notes_count, notes_total) = st.banknotes.active_stats();
    let ah = st.auction.metrics_24h();
    let (open_orders, orders_escrow) = st.orders.metrics();

    let supply_money = Money::from_minor(
        stats
            .total_supply_minor
            .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64,
    );
    let supply_s = st.ledger.format_money(supply_money);
    let notes_s = st.ledger.format_money(notes_total);
    let treas_bal_s = st.ledger.format_money(treasury.balance);
    let treas_col_s = st.ledger.format_money(treasury.total_collected);
    let ah_vol_s = st.ledger.format_money(ah.volume_24h);
    let esc_s = st.ledger.format_money(orders_escrow);

    send_reply(sender, theme.divider());
    let hdr = st.app.i18n.tr(&loc, "cmd.eco.metrics.header", &[]);
    send_reply(sender, st.app.prefix().legacy(&hdr));

    let l1 = st.app.i18n.tr(
        &loc,
        "cmd.eco.metrics.supply",
        &[
            ("supply", &supply_s),
            ("accounts", &stats.indexed_accounts.to_string()),
        ],
    );
    send_reply(sender, legacy(&format!("  {l1}")));

    let l2 = st.app.i18n.tr(
        &loc,
        "cmd.eco.metrics.banknotes",
        &[("count", &notes_count.to_string()), ("total", &notes_s)],
    );
    send_reply(sender, legacy(&format!("  {l2}")));

    let l3 = st.app.i18n.tr(
        &loc,
        "cmd.eco.metrics.treasury",
        &[("balance", &treas_bal_s), ("collected", &treas_col_s)],
    );
    send_reply(sender, legacy(&format!("  {l3}")));

    let l4 = st.app.i18n.tr(
        &loc,
        "cmd.eco.metrics.auction",
        &[
            ("active", &ah.active_listings.to_string()),
            ("sales", &ah.sales_24h.to_string()),
            ("volume", &ah_vol_s),
        ],
    );
    send_reply(sender, legacy(&format!("  {l4}")));

    let l5 = st.app.i18n.tr(
        &loc,
        "cmd.eco.metrics.orders",
        &[("active", &open_orders.to_string()), ("escrow", &esc_s)],
    );
    send_reply(sender, legacy(&format!("  {l5}")));

    if !ah.top_items_24h.is_empty() {
        let top_hdr = st.app.i18n.tr(&loc, "cmd.eco.metrics.top_header", &[]);
        send_reply(sender, legacy(&format!("  {top_hdr}")));
        for (i, (key, vol, qty)) in ah.top_items_24h.iter().enumerate() {
            let vol_s = st.ledger.format_money(*vol);
            let row = st.app.i18n.tr(
                &loc,
                "cmd.eco.metrics.top_row",
                &[
                    ("rank", &(i + 1).to_string()),
                    ("item", short_item_key(key)),
                    ("qty", &qty.to_string()),
                    ("volume", &vol_s),
                ],
            );
            send_reply(sender, legacy(&format!("    {row}")));
        }
    }
    send_reply(sender, theme.divider());
}

async fn admin_give_all(
    st: &EcoState,
    sender: &CommandSender,
    server: &Server,
    args: &ConsumedArgs,
) -> Result<i32, CommandError> {
    let loc = sender_locale(&st.app, sender);
    let raw = get_arg_str(args, "amount").unwrap_or_default();
    let Some(amount) = st.ledger.parse_money(&raw).filter(|m| m.is_positive()) else {
        let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    };

    let players = server.get_all_players();
    if players.is_empty() {
        let msg = st.app.i18n.tr(&loc, "cmd.eco.giveall_empty", &[]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    }

    let amt_s = st.ledger.format_money(amount);
    let mut paid = 0usize;
    let mut total_given = Money::ZERO;
    for p in players {
        let uuid = ExaUuid::from_wit(p.get_id());
        if st
            .ledger
            .deposit_admin(uuid, amount, "admin eco giveall", None)
            .await
            .is_ok()
        {
            paid += 1;
            total_given = total_given.saturating_add(amount);
            let p_loc = st.app.player_langs.resolve_for_player(&p);
            let notice = st
                .app
                .i18n
                .tr(&p_loc, "cmd.eco.giveall_received", &[("amount", &amt_s)]);
            st.app.prefix().send(&p, &notice);
        }
    }

    let total_s = st.ledger.format_money(total_given);
    let summary = st.app.i18n.tr(
        &loc,
        "cmd.eco.giveall_done",
        &[
            ("count", &paid.to_string()),
            ("amount", &amt_s),
            ("total", &total_s),
        ],
    );
    send_reply(sender, st.app.prefix().legacy(&summary));
    Ok(1)
}

enum AdminBalanceOp {
    Give,
    Take,
    Set,
    Reset,
}

async fn admin_mutate_balance(
    st: &EcoState,
    sender: &CommandSender,
    server: &Server,
    args: &ConsumedArgs,
    op: AdminBalanceOp,
) -> Result<i32, CommandError> {
    let loc = sender_locale(&st.app, sender);
    let target_raw = get_arg_str(args, "player").unwrap_or_default();
    let Some((uuid, name)) = resolve_target(st, server, &target_raw).await else {
        let msg = st
            .app
            .i18n
            .tr(&loc, "error.player_not_found", &[("player", &target_raw)]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    };

    let amount = match op {
        AdminBalanceOp::Reset => st.app.config.read(|c| c.ledger.currency.starting_money()),
        _ => {
            let raw = get_arg_str(args, "amount").unwrap_or_default();
            match st.ledger.parse_money(&raw) {
                Some(m) => m,
                None => {
                    let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                    send_reply(sender, st.app.prefix().legacy(&msg));
                    return Ok(0);
                }
            }
        }
    };

    let res = match op {
        AdminBalanceOp::Give => st.ledger.deposit_admin(uuid, amount, "admin eco give", None).await,
        AdminBalanceOp::Take => st.ledger.withdraw_admin(uuid, amount, "admin eco take", None).await,
        AdminBalanceOp::Set => st.ledger.set_balance(uuid, amount, "admin eco set").await,
        AdminBalanceOp::Reset => st.ledger.set_balance(uuid, amount, "admin eco reset").await,
    };

    match res {
        Ok(receipt) => {
            let amt_s = st.ledger.format_money(amount);
            let bal_s = st.ledger.format_money(receipt.new_balance);
            let key = match op {
                AdminBalanceOp::Give => "cmd.eco.give",
                AdminBalanceOp::Take => "cmd.eco.take",
                AdminBalanceOp::Set => "cmd.eco.set",
                AdminBalanceOp::Reset => "cmd.eco.reset",
            };
            let msg = st.app.i18n.tr(
                &loc,
                key,
                &[("player", &name), ("amount", &amt_s), ("balance", &bal_s)],
            );
            send_reply(sender, st.app.prefix().legacy(&msg));
        }
        Err(err) => {
            let msg = st
                .app
                .i18n
                .tr(&loc, "error.ledger", &[("reason", &err.to_string())]);
            send_reply(sender, st.app.prefix().legacy(&msg));
        }
    }
    Ok(1)
}

async fn admin_set_frozen(
    st: &EcoState,
    sender: &CommandSender,
    server: &Server,
    args: &ConsumedArgs,
    frozen: bool,
) -> Result<i32, CommandError> {
    let loc = sender_locale(&st.app, sender);
    let target_raw = get_arg_str(args, "player").unwrap_or_default();
    let Some((uuid, name)) = resolve_target(st, server, &target_raw).await else {
        let msg = st
            .app
            .i18n
            .tr(&loc, "error.player_not_found", &[("player", &target_raw)]);
        send_reply(sender, st.app.prefix().legacy(&msg));
        return Ok(0);
    };

    match st.ledger.set_frozen(uuid, frozen) {
        Ok(()) => {
            let key = if frozen {
                "cmd.eco.frozen"
            } else {
                "cmd.eco.unfrozen"
            };
            let msg = st.app.i18n.tr(&loc, key, &[("player", &name)]);
            send_reply(sender, st.app.prefix().legacy(&msg));
        }
        Err(err) => {
            let msg = st
                .app
                .i18n
                .tr(&loc, "error.ledger", &[("reason", &err.to_string())]);
            send_reply(sender, st.app.prefix().legacy(&msg));
        }
    }
    Ok(1)
}

async fn register_trade_cmd(
    context: &Context,
    state: Arc<EcoState>,
    suggest_players: ExaPlayerSuggest,
) {
    let cmd = Command::new(&["trade".into()], "Safe player-to-player trading")
        .then(
            CommandNode::literal("accept")
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("trade"),
                    |st, player, server, _args| async move {
                        st.trade.accept_request(&server, &player, None).await;
                        Ok(1)
                    },
                ))
                .then(
                    CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                        .suggest(suggest_players.clone())
                        .execute(state.app.kit.player_cmd(
                            Arc::clone(&state),
                            Some("trade"),
                            |st, player, server, args| async move {
                                let name = get_arg_str(&args, "player");
                                st.trade
                                    .accept_request(&server, &player, name.as_deref())
                                    .await;
                                Ok(1)
                            },
                        )),
                ),
        )
        .then(
            CommandNode::literal("deny")
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("trade"),
                    |st, player, server, _args| async move {
                        st.trade.deny_request(&server, &player, None);
                        Ok(1)
                    },
                ))
                .then(
                    CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                        .suggest(suggest_players.clone())
                        .execute(state.app.kit.player_cmd(
                            Arc::clone(&state),
                            Some("trade"),
                            |st, player, server, args| async move {
                                let name = get_arg_str(&args, "player");
                                st.trade.deny_request(&server, &player, name.as_deref());
                                Ok(1)
                            },
                        )),
                ),
        )
        .then(CommandNode::literal("toggle").execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            Some("trade"),
            |st, player, _server, _args| async move {
                let uuid = ExaUuid::from_wit(player.get_id());
                let loc = st.app.player_langs.resolve_for_player(&player);
                let enabled = st.trade.toggle_requests(uuid);
                let key = if enabled {
                    "trade.toggle_on"
                } else {
                    "trade.toggle_off"
                };
                let msg = st.app.i18n.tr(&loc, key, &[]);
                st.app.prefix().send(&player, &msg);
                Ok(1)
            },
        )))
        .then(
            CommandNode::argument("player", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_players)
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("trade"),
                    |st, player, server, args| async move {
                        let target_name = get_arg_str(&args, "player").unwrap_or_default();
                        let loc = st.app.player_langs.resolve_for_player(&player);
                        let Some(target) = server.get_player_by_name(&target_name) else {
                            let msg = st.app.i18n.tr(
                                &loc,
                                "error.player_offline",
                                &[("player", &target_name)],
                            );
                            st.app.prefix().send(&player, &msg);
                            return Ok(0);
                        };
                        st.trade.send_request(&server, &player, &target).await;
                        Ok(1)
                    },
                )),
        );
    state.app.register_command(context, cmd, "trade").await;
}

struct ShopCategorySuggest(Arc<ShopService>);

impl CommandSuggestionHandler for ShopCategorySuggest {
    async fn suggest(
        &self,
        _sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let pfx = request.remaining.trim().to_ascii_lowercase();
        let values = self
            .0
            .categories()
            .into_iter()
            .filter(|c| c.id.to_ascii_lowercase().starts_with(&pfx))
            .map(|c| CommandSuggestion {
                value: c.id,
                tooltip: None,
            })
            .collect();
        CommandSuggestions {
            start: request.start,
            length: request.remaining.len() as u32,
            values,
        }
    }
}

async fn register_shop_cmds(context: &Context, state: Arc<EcoState>) {
    let shop_cmd = Command::new(&["shop".into()], "Open server shop")
        .execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            Some("shop"),
            |st, player, server, _args| async move {
                if let Some(gui) = st.app.gui() {
                    st.shop.open_categories_gui(gui, &server, &player).await;
                }
                Ok(1)
            },
        ))
        .then(
            CommandNode::argument("category", &ArgumentType::String(StringType::SingleWord))
                .suggest(ShopCategorySuggest(Arc::clone(&state.shop)))
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("shop"),
                    |st, player, server, args| async move {
                        let cat = get_arg_str(&args, "category").unwrap_or_default();
                        if st.shop.category_items(&cat).is_empty() {
                            let loc = st.app.player_langs.resolve_for_player(&player);
                            let msg = st.app.i18n.tr(
                                &loc,
                                "shop.err.category_not_found",
                                &[("category", &cat)],
                            );
                            st.app.prefix().send(&player, &msg);
                            return Ok(0);
                        }
                        if let Some(gui) = st.app.gui() {
                            st.shop.open_category_gui(gui, &server, &player, cat).await;
                        }
                        Ok(1)
                    },
                )),
        );
    state.app.register_command(context, shop_cmd, "shop").await;

    let sell_cmd = Command::new(&["sell".into()], "Sell items to the server shop")
        .execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            Some("sell"),
            |st, player, server, _args| async move {
                if let Some(gui) = st.app.gui() {
                    st.shop.open_sell_gui(gui, &server, &player).await;
                }
                Ok(1)
            },
        ))
        .then(CommandNode::literal("gui").execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            Some("sell"),
            |st, player, server, _args| async move {
                if let Some(gui) = st.app.gui() {
                    st.shop.open_sell_gui(gui, &server, &player).await;
                }
                Ok(1)
            },
        )))
        .then(CommandNode::literal("hand").execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            Some("sell"),
            |st, player, _server, _args| async move {
                let loc = st.app.player_langs.resolve_for_player(&player);
                match st.shop.sell_hand(&player).await {
                    Ok(summary) if summary.total_items > 0 => {
                        let earned = st
                            .ledger
                            .format_currency(summary.currency.as_deref(), summary.total_payout);
                        let msg = st.app.i18n.tr(
                            &loc,
                            "shop.sold_summary",
                            &[
                                ("qty", &summary.total_items.to_string()),
                                ("amount", &earned),
                            ],
                        );
                        st.app.prefix().send(&player, &msg);
                    }
                    Ok(summary) if summary.skipped_quota > 0 => {
                        let msg = st.app.i18n.tr(&loc, "shop.quota_reached", &[]);
                        st.app.prefix().send(&player, &msg);
                    }
                    Ok(_) => {
                        let msg = st.app.i18n.tr(&loc, "shop.nothing_to_sell", &[]);
                        st.app.prefix().send(&player, &msg);
                    }
                    Err(err_key) => {
                        let msg = st.app.i18n.tr(&loc, &err_key, &[]);
                        st.app.prefix().send(&player, &msg);
                    }
                }
                Ok(1)
            },
        )))
        .then(CommandNode::literal("all").execute(state.app.kit.player_cmd(
            Arc::clone(&state),
            Some("sell"),
            |st, player, _server, _args| async move {
                let loc = st.app.player_langs.resolve_for_player(&player);
                match st.shop.sell_all(&player).await {
                    Ok(summary) if summary.total_items > 0 => {
                        let earned = st
                            .ledger
                            .format_currency(summary.currency.as_deref(), summary.total_payout);
                        let msg = st.app.i18n.tr(
                            &loc,
                            "shop.sold_summary",
                            &[
                                ("qty", &summary.total_items.to_string()),
                                ("amount", &earned),
                            ],
                        );
                        st.app.prefix().send(&player, &msg);
                    }
                    Ok(summary) if summary.skipped_quota > 0 => {
                        let msg = st.app.i18n.tr(&loc, "shop.quota_reached", &[]);
                        st.app.prefix().send(&player, &msg);
                    }
                    Ok(_) => {
                        let msg = st.app.i18n.tr(&loc, "shop.nothing_to_sell", &[]);
                        st.app.prefix().send(&player, &msg);
                    }
                    Err(err_key) => {
                        let msg = st.app.i18n.tr(&loc, &err_key, &[]);
                        st.app.prefix().send(&player, &msg);
                    }
                }
                Ok(1)
            },
        )));
    state.app.register_command(context, sell_cmd, "sell").await;
}

struct QuickAmountSuggest;

impl CommandSuggestionHandler for QuickAmountSuggest {
    async fn suggest(
        &self,
        _sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let pfx = request.remaining.trim().to_ascii_lowercase();
        let values = ["100", "500", "1k", "10k", "100k", "1m"]
            .into_iter()
            .filter(|v| v.starts_with(&pfx))
            .map(|v| CommandSuggestion {
                value: v.to_owned(),
                tooltip: None,
            })
            .collect();
        CommandSuggestions {
            start: request.start,
            length: request.remaining.len() as u32,
            values,
        }
    }
}

#[derive(Clone)]
struct ItemKeySuggest {
    shop: Arc<ShopService>,
    auction: Arc<AuctionService>,
}

impl CommandSuggestionHandler for ItemKeySuggest {
    async fn suggest(
        &self,
        _sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let pfx = request
            .remaining
            .trim()
            .to_ascii_lowercase()
            .trim_start_matches("minecraft:")
            .to_owned();
        let mut set = BTreeSet::new();
        for key in [
            "diamond",
            "emerald",
            "iron_ingot",
            "gold_ingot",
            "netherite_ingot",
            "ancient_debris",
            "ender_pearl",
            "obsidian",
            "golden_carrot",
            "elytra",
            "totem_of_undying",
            "enchanted_golden_apple",
        ] {
            set.insert(key.to_owned());
        }
        for k in self.shop.all_item_keys() {
            set.insert(short_item_key(&k).to_owned());
        }
        for k in self.auction.known_item_keys() {
            set.insert(short_item_key(&k).to_owned());
        }
        let values = set
            .into_iter()
            .filter(|k| k.starts_with(&pfx))
            .take(25)
            .map(|value| CommandSuggestion {
                value,
                tooltip: None,
            })
            .collect();
        CommandSuggestions {
            start: request.start,
            length: request.remaining.len() as u32,
            values,
        }
    }
}

struct ListingIdSuggest {
    auction: Arc<AuctionService>,
    perms: PermRegistry,
}

impl CommandSuggestionHandler for ListingIdSuggest {
    async fn suggest(
        &self,
        sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let pfx = request.remaining.trim().trim_start_matches('#');
        let is_admin = sender.has_permission(self.perms.node("admin")).await;
        let only_seller = if is_admin {
            None
        } else {
            sender.as_player().map(|p| ExaUuid::from_wit(p.get_id()))
        };
        let values = self
            .auction
            .active_listing_ids(only_seller, 25)
            .into_iter()
            .map(|(id, _)| id.to_string())
            .filter(|id_s| id_s.starts_with(pfx))
            .map(|value| CommandSuggestion {
                value,
                tooltip: None,
            })
            .collect();
        CommandSuggestions {
            start: request.start,
            length: request.remaining.len() as u32,
            values,
        }
    }
}

struct OrderIdSuggest {
    orders: Arc<OrderService>,
    perms: PermRegistry,
    own_only: bool,
}

impl CommandSuggestionHandler for OrderIdSuggest {
    async fn suggest(
        &self,
        sender: CommandSender,
        _server: Server,
        request: SuggestionRequest,
    ) -> CommandSuggestions {
        let pfx = request.remaining.trim().trim_start_matches('#');
        let viewer = sender.as_player().map(|p| ExaUuid::from_wit(p.get_id()));
        let (only_buyer, exclude_buyer) = if self.own_only {
            let is_admin = sender.has_permission(self.perms.node("admin")).await;
            if is_admin { (None, None) } else { (viewer, None) }
        } else {
            (None, viewer)
        };
        let values = self
            .orders
            .active_order_ids(only_buyer, exclude_buyer, 25)
            .into_iter()
            .map(|(id, _)| id.to_string())
            .filter(|id_s| id_s.starts_with(pfx))
            .map(|value| CommandSuggestion {
                value,
                tooltip: None,
            })
            .collect();
        CommandSuggestions {
            start: request.start,
            length: request.remaining.len() as u32,
            values,
        }
    }
}

async fn register_ah_cmd(context: &Context, state: Arc<EcoState>) {
    let suggest_items = ItemKeySuggest {
        shop: Arc::clone(&state.shop),
        auction: Arc::clone(&state.auction),
    };
    let suggest_listing_ids = ListingIdSuggest {
        auction: Arc::clone(&state.auction),
        perms: state.app.perms,
    };

    let cmd = Command::new(
        &["ah".into(), "auction".into()],
        "Open auction house & unified marketplace",
    )
    .execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("ah.use"),
        |st, player, server, _args| async move {
            open_market(&st, &server, &player, MarketTab::Listings, None).await;
            Ok(1)
        },
    ))
    .then(CommandNode::literal("my").execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("ah.use"),
        |st, player, server, _args| async move {
            open_market(&st, &server, &player, MarketTab::MyDeals, None).await;
            Ok(1)
        },
    )))
    .then(
        CommandNode::literal("price")
            .execute(cmd_fn(
                Arc::clone(&state),
                |st, sender, _server, _args| async move {
                    require_perm(&sender, st.app.perms, "ah.use").await?;
                    let loc = sender_locale(&st.app, &sender);
                    let Some(player) = sender.as_player() else {
                        let msg = st.app.i18n.tr(&loc, "market.err.empty_hand", &[]);
                        send_reply(&sender, st.app.prefix().legacy(&msg));
                        return Ok(0);
                    };
                    let pinv = player.get_inventory();
                    let Some(hand_stack) = pinv.get_main_hand() else {
                        let msg = st.app.i18n.tr(&loc, "market.err.empty_hand", &[]);
                        send_reply(&sender, st.app.prefix().legacy(&msg));
                        return Ok(0);
                    };
                    let Ok(Some(snap)) = ItemSnapshot::from_stack(&hand_stack).await else {
                        let msg = st.app.i18n.tr(&loc, "market.err.empty_hand", &[]);
                        send_reply(&sender, st.app.prefix().legacy(&msg));
                        return Ok(0);
                    };
                    let Some(key) = snap.normalized_item_id() else {
                        let msg = st.app.i18n.tr(&loc, "market.err.invalid_item", &[]);
                        send_reply(&sender, st.app.prefix().legacy(&msg));
                        return Ok(0);
                    };
                    send_price_report(&st, &sender, &key);
                    Ok(1)
                },
            ))
            .then(
                CommandNode::argument("item", &ArgumentType::String(StringType::SingleWord))
                    .suggest(suggest_items.clone())
                    .execute(cmd_fn(
                        Arc::clone(&state),
                        |st, sender, _server, args| async move {
                            require_perm(&sender, st.app.perms, "ah.use").await?;
                            let raw = get_arg_str(&args, "item").unwrap_or_default();
                            let norm = normalize_item_key(&raw);
                            if norm.is_empty() || norm == "minecraft:air" {
                                let loc = sender_locale(&st.app, &sender);
                                let msg = st.app.i18n.tr(&loc, "market.err.invalid_item", &[]);
                                send_reply(&sender, st.app.prefix().legacy(&msg));
                                return Ok(0);
                            }
                            send_price_report(&st, &sender, &norm);
                            Ok(1)
                        },
                    )),
            ),
    )
    .then(
        CommandNode::literal("sell").then(
            CommandNode::argument("price", &ArgumentType::String(StringType::SingleWord))
                .suggest(QuickAmountSuggest)
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("ah.sell"),
                    |st, player, server, args| async move {
                        handle_ah_sell(&st, &server, &player, &args, false).await
                    },
                ))
                .then(
                    CommandNode::argument("hours", &ArgumentType::Integer((Some(1), Some(720))))
                        .execute(state.app.kit.player_cmd(
                            Arc::clone(&state),
                            Some("ah.sell"),
                            |st, player, server, args| async move {
                                handle_ah_sell(&st, &server, &player, &args, true).await
                            },
                        )),
                ),
        ),
    )
    .then(
        CommandNode::literal("watch").then(
            CommandNode::argument("item", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_items.clone())
                .then(
                    CommandNode::argument(
                        "max_price",
                        &ArgumentType::String(StringType::SingleWord),
                    )
                    .suggest(QuickAmountSuggest)
                    .execute(state.app.kit.player_cmd(
                        Arc::clone(&state),
                        Some("ah.use"),
                        |st, player, _server, args| async move {
                            let loc = st.app.player_langs.resolve_for_player(&player);
                            let raw_item = get_arg_str(&args, "item").unwrap_or_default();
                            let raw_price = get_arg_str(&args, "max_price").unwrap_or_default();
                            let Some(max_price) = st.ledger.parse_money(&raw_price) else {
                                let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                                st.app.prefix().send(&player, &msg);
                                return Ok(0);
                            };
                            let uuid = ExaUuid::from_wit(player.get_id());
                            match st.auction.add_watch(uuid, &raw_item, max_price) {
                                Ok((item_key, updated)) => {
                                    let price_s = st.ledger.format_money(max_price);
                                    let key = if updated {
                                        "ah.watch.updated"
                                    } else {
                                        "ah.watch.added"
                                    };
                                    let msg = st.app.i18n.tr(
                                        &loc,
                                        key,
                                        &[
                                            ("item", short_item_key(&item_key)),
                                            ("price", &price_s),
                                        ],
                                    );
                                    st.app.prefix().send(&player, &msg);
                                }
                                Err(err) => {
                                    send_market_error(&st.app, &st.ledger, &player, &loc, &err);
                                }
                            }
                            Ok(1)
                        },
                    )),
                ),
        ),
    )
    .then(
        CommandNode::literal("unwatch").then(
            CommandNode::argument("item", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_items)
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("ah.use"),
                    |st, player, _server, args| async move {
                        let loc = st.app.player_langs.resolve_for_player(&player);
                        let raw_item = get_arg_str(&args, "item").unwrap_or_default();
                        let uuid = ExaUuid::from_wit(player.get_id());
                        let norm = normalize_item_key(&raw_item);
                        let short = short_item_key(&norm);
                        let key = if st.auction.remove_watch(uuid, &raw_item) {
                            "ah.watch.removed"
                        } else {
                            "ah.watch.not_found"
                        };
                        let msg = st.app.i18n.tr(&loc, key, &[("item", short)]);
                        st.app.prefix().send(&player, &msg);
                        Ok(1)
                    },
                )),
        ),
    )
    .then(CommandNode::literal("watchlist").execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("ah.use"),
        |st, player, _server, _args| async move {
            let loc = st.app.player_langs.resolve_for_player(&player);
            let theme = st.app.kit.current_theme();
            let uuid = ExaUuid::from_wit(player.get_id());
            let entries = st.auction.list_watches(uuid);
            player.send_system_message(theme.divider(), false);
            let hdr = st.app.i18n.tr(&loc, "ah.watch.header", &[]);
            st.app.prefix().send(&player, &hdr);
            if entries.is_empty() {
                let empty = st.app.i18n.tr(&loc, "ah.watch.empty", &[]);
                player.send_system_message(legacy(&format!("  {empty}")), false);
            } else {
                for e in entries {
                    let price_s = st.ledger.format_money(e.max_unit_price);
                    let row = st.app.i18n.tr(
                        &loc,
                        "ah.watch.row",
                        &[("item", short_item_key(&e.item_key)), ("price", &price_s)],
                    );
                    player.send_system_message(legacy(&row), false);
                }
            }
            player.send_system_message(theme.divider(), false);
            Ok(1)
        },
    )))
    .then(
        CommandNode::literal("search").then(
            CommandNode::argument("query", &ArgumentType::String(StringType::SingleWord)).execute(
                state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("ah.use"),
                    |st, player, server, args| async move {
                        let q = get_arg_str(&args, "query");
                        open_market(&st, &server, &player, MarketTab::Listings, q).await;
                        Ok(1)
                    },
                ),
            ),
        ),
    )
    .then(
        CommandNode::literal("cancel").then(
            CommandNode::argument("id", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_listing_ids)
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("ah.use"),
                    |st, player, _server, args| async move {
                        let loc = st.app.player_langs.resolve_for_player(&player);
                        let raw_id = get_arg_str(&args, "id").unwrap_or_default();
                        let Ok(id) = raw_id.trim().trim_start_matches('#').parse::<u64>() else {
                            let msg = st.app.i18n.tr(&loc, "error.invalid_number", &[]);
                            st.app.prefix().send(&player, &msg);
                            return Ok(0);
                        };
                        let is_admin = player
                            .has_permission(st.app.perms.node("admin"))
                            .await;
                        match st.auction.cancel_listing(&player, id, is_admin).await {
                            Ok(l) => {
                                let msg = st.app.i18n.tr(
                                    &loc,
                                    "ah.cancelled",
                                    &[("item", &l.item_label)],
                                );
                                st.app.prefix().send(&player, &msg);
                            }
                            Err(err) => {
                                send_market_error(&st.app, &st.ledger, &player, &loc, &err);
                            }
                        }
                        Ok(1)
                    },
                )),
        ),
    )
    .then(CommandNode::literal("mailbox").execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("ah.use"),
        |st, player, server, _args| async move {
            open_market(&st, &server, &player, MarketTab::Mailbox, None).await;
            Ok(1)
        },
    )))
    .then(CommandNode::literal("claims").execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("ah.use"),
        |st, player, server, _args| async move {
            open_market(&st, &server, &player, MarketTab::Mailbox, None).await;
            Ok(1)
        },
    )))
    .then(CommandNode::literal("history").execute(cmd_fn(
        Arc::clone(&state),
        |st, sender, _server, _args| async move {
            require_perm(&sender, st.app.perms, "ah.use").await?;
            let loc = sender_locale(&st.app, &sender);
            let recs = st.auction.recent_history(10);
            let hdr = st.app.i18n.tr(&loc, "ah.history.header", &[]);
            send_reply(&sender, st.app.prefix().legacy(&hdr));
            if recs.is_empty() {
                let e = st.app.i18n.tr(&loc, "ah.history.empty", &[]);
                send_reply(&sender, legacy(&format!("  {e}")));
            } else {
                for r in recs {
                    let price_s = st.ledger.format_money(r.total_price);
                    let line = st.app.i18n.tr(
                        &loc,
                        "ah.history.row",
                        &[
                            ("qty", &r.qty.to_string()),
                            ("item", short_item_key(&r.item_key)),
                            ("seller", &r.seller_name),
                            ("buyer", &r.buyer_name),
                            ("price", &price_s),
                        ],
                    );
                    send_reply(&sender, legacy(&line));
                }
            }
            Ok(1)
        },
    )));

    state.app.register_command(context, cmd, "ah.use").await;
}

fn send_price_report(st: &EcoState, sender: &CommandSender, norm_item_key: &str) {
    let loc = sender_locale(&st.app, sender);
    let short = short_item_key(norm_item_key);
    let theme = st.app.kit.current_theme();

    send_reply(sender, theme.divider());
    let hdr = st
        .app
        .i18n
        .tr(&loc, "ah.price.header", &[("item", short)]);
    send_reply(sender, st.app.prefix().legacy(&hdr));

    if let Some(stats) = st.auction.price_stats(norm_item_key) {
        let avg_s = st.ledger.format_money(stats.avg_unit_price);
        let min_s = st.ledger.format_money(stats.min_unit_price);
        let max_s = st.ledger.format_money(stats.max_unit_price);
        let last_s = st.ledger.format_money(stats.last_unit_price);
        let cnt_s = stats.sales_count.to_string();
        let line = st.app.i18n.tr(
            &loc,
            "ah.price.ah_stats",
            &[
                ("avg", &avg_s),
                ("min", &min_s),
                ("max", &max_s),
                ("last", &last_s),
                ("count", &cnt_s),
            ],
        );
        send_reply(sender, legacy(&format!("  {line}")));
    } else {
        let line = st.app.i18n.tr(&loc, "ah.price.ah_none", &[]);
        send_reply(sender, legacy(&format!("  {line}")));
    }

    let active: Vec<_> = st
        .auction
        .query(ListingCategory::All, ListingSort::PriceAsc, Some(short), None)
        .into_iter()
        .filter(|l| l.item_key == norm_item_key)
        .collect();
    if let Some(lowest) = active.first() {
        let price_s = st.ledger.format_money(lowest.price);
        let line = st.app.i18n.tr(
            &loc,
            "ah.price.ah_active",
            &[
                ("count", &active.len().to_string()),
                ("price", &price_s),
                ("qty", &lowest.item.count().to_string()),
            ],
        );
        send_reply(sender, legacy(&format!("  {line}")));
    }

    if st.app.config.read(|c| c.modules.shop)
        && let Some(shop_item) = st.shop.find_item(norm_item_key)
    {
        let buy_s = st
            .shop
            .effective_buy_unit(&shop_item)
            .map(|m| st.ledger.format_money(m))
            .unwrap_or_else(|| "-".to_owned());
        let sell_s = st
            .shop
            .effective_sell_unit(&shop_item, 1.0)
            .map(|m| st.ledger.format_money(m))
            .unwrap_or_else(|| "-".to_owned());
        let factor_pct = (st.shop.current_price_factor(norm_item_key) * 100.0).round() as i64;
        let line = st.app.i18n.tr(
            &loc,
            "ah.price.shop_row",
            &[
                ("buy", &buy_s),
                ("sell", &sell_s),
                ("factor", &factor_pct.to_string()),
            ],
        );
        send_reply(sender, legacy(&format!("  {line}")));
    }

    send_reply(sender, theme.divider());
}

async fn handle_ah_sell(
    st: &EcoState,
    server: &Server,
    player: &Player,
    args: &ConsumedArgs,
    has_hours: bool,
) -> Result<i32, CommandError> {
    let loc = st.app.player_langs.resolve_for_player(player);
    let price_raw = get_arg_str(args, "price").unwrap_or_default();
    let Some(price) = st.ledger.parse_money(&price_raw) else {
        let msg = st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
        st.app.prefix().send(player, &msg);
        return Ok(0);
    };
    let hours = if has_hours {
        get_arg_i64(args, "hours").map(|h| h.max(1) as u64)
    } else {
        None
    };

    match st.auction.create_listing(player, price, hours).await {
        Ok((listing, fee)) => {
            let price_s = st.ledger.format_money(listing.price);
            let fee_s = st.ledger.format_money(fee);
            let msg = if fee.is_positive() {
                st.app.i18n.tr(
                    &loc,
                    "ah.listed_fee",
                    &[
                        ("item", &listing.item_label),
                        ("price", &price_s),
                        ("fee", &fee_s),
                    ],
                )
            } else {
                st.app.i18n.tr(
                    &loc,
                    "ah.listed",
                    &[("item", &listing.item_label), ("price", &price_s)],
                )
            };
            st.app.prefix().send(player, &msg);
            st.auction.notify_watchers(server, &listing);
        }
        Err(err) => send_market_error(&st.app, &st.ledger, player, &loc, &err),
    }
    Ok(1)
}

async fn register_orders_cmd(context: &Context, state: Arc<EcoState>) {
    let suggest_items = ItemKeySuggest {
        shop: Arc::clone(&state.shop),
        auction: Arc::clone(&state.auction),
    };
    let suggest_fill_ids = OrderIdSuggest {
        orders: Arc::clone(&state.orders),
        perms: state.app.perms,
        own_only: false,
    };
    let suggest_cancel_ids = OrderIdSuggest {
        orders: Arc::clone(&state.orders),
        perms: state.app.perms,
        own_only: true,
    };

    let cmd = Command::new(
        &["orders".into(), "buyorders".into(), "bo".into()],
        "Open buy orders exchange",
    )
    .execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("orders.use"),
        |st, player, server, _args| async move {
            open_market(&st, &server, &player, MarketTab::Orders, None).await;
            Ok(1)
        },
    ))
    .then(CommandNode::literal("my").execute(state.app.kit.player_cmd(
        Arc::clone(&state),
        Some("orders.use"),
        |st, player, server, _args| async move {
            open_market(&st, &server, &player, MarketTab::MyDeals, None).await;
            Ok(1)
        },
    )))
    .then(
        CommandNode::literal("create").then(
            CommandNode::argument("item", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_items)
                .then(
                    CommandNode::argument("qty", &ArgumentType::Integer((Some(1), Some(100_000))))
                        .then(
                            CommandNode::argument(
                                "price",
                                &ArgumentType::String(StringType::SingleWord),
                            )
                            .suggest(QuickAmountSuggest)
                            .execute(state.app.kit.player_cmd(
                                Arc::clone(&state),
                                Some("orders.create"),
                                |st, player, _server, args| async move {
                                    let loc = st.app.player_langs.resolve_for_player(&player);
                                    let raw_item = get_arg_str(&args, "item").unwrap_or_default();
                                    let qty = get_arg_i64(&args, "qty").unwrap_or(0).max(0) as u32;
                                    let raw_price = get_arg_str(&args, "price").unwrap_or_default();
                                    let Some(unit_price) = st.ledger.parse_money(&raw_price) else {
                                        let msg =
                                            st.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                                        st.app.prefix().send(&player, &msg);
                                        return Ok(0);
                                    };

                                    match st
                                        .orders
                                        .create_order(&player, &raw_item, qty, unit_price)
                                        .await
                                    {
                                        Ok((order, fee)) => {
                                            let unit_s = st.ledger.format_money(order.unit_price);
                                            let esc_s =
                                                st.ledger.format_money(order.escrow_remaining);
                                            let fee_s = st.ledger.format_money(fee);
                                            let msg = st.app.i18n.tr(
                                                &loc,
                                                "orders.created",
                                                &[
                                                    ("id", &order.id.to_string()),
                                                    ("qty", &order.total_qty.to_string()),
                                                    ("item", short_item_key(&order.item_key)),
                                                    ("price", &unit_s),
                                                    ("escrow", &esc_s),
                                                    ("fee", &fee_s),
                                                ],
                                            );
                                            st.app.prefix().send(&player, &msg);
                                        }
                                        Err(err) => {
                                            send_market_error(
                                                &st.app,
                                                &st.ledger,
                                                &player,
                                                &loc,
                                                &err,
                                            );
                                        }
                                    }
                                    Ok(1)
                                },
                            )),
                        ),
                ),
        ),
    )
    .then(
        CommandNode::literal("fill").then(
            CommandNode::argument("id", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_fill_ids)
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("orders.use"),
                    |st, player, server, args| async move {
                        handle_order_fill(&st, &server, &player, &args, false).await
                    },
                ))
                .then(
                    CommandNode::argument("qty", &ArgumentType::Integer((Some(1), Some(100_000))))
                        .execute(state.app.kit.player_cmd(
                            Arc::clone(&state),
                            Some("orders.use"),
                            |st, player, server, args| async move {
                                handle_order_fill(&st, &server, &player, &args, true).await
                            },
                        )),
                ),
        ),
    )
    .then(
        CommandNode::literal("cancel").then(
            CommandNode::argument("id", &ArgumentType::String(StringType::SingleWord))
                .suggest(suggest_cancel_ids)
                .execute(state.app.kit.player_cmd(
                    Arc::clone(&state),
                    Some("orders.use"),
                    |st, player, _server, args| async move {
                        let loc = st.app.player_langs.resolve_for_player(&player);
                        let raw_id = get_arg_str(&args, "id").unwrap_or_default();
                        let Ok(id) = raw_id.trim().trim_start_matches('#').parse::<u64>() else {
                            let msg = st.app.i18n.tr(&loc, "error.invalid_number", &[]);
                            st.app.prefix().send(&player, &msg);
                            return Ok(0);
                        };
                        let is_admin = player
                            .has_permission(st.app.perms.node("admin"))
                            .await;
                        match st.orders.cancel_order(&player, id, is_admin).await {
                            Ok((o, refund)) => {
                                let ref_s = st.ledger.format_money(refund);
                                let msg = st.app.i18n.tr(
                                    &loc,
                                    "orders.cancelled",
                                    &[
                                        ("item", short_item_key(&o.item_key)),
                                        ("amount", &ref_s),
                                    ],
                                );
                                st.app.prefix().send(&player, &msg);
                            }
                            Err(err) => {
                                send_market_error(&st.app, &st.ledger, &player, &loc, &err);
                            }
                        }
                        Ok(1)
                    },
                )),
        ),
    );

    state.app.register_command(context, cmd, "orders.use").await;
}

async fn handle_order_fill(
    st: &EcoState,
    server: &Server,
    player: &Player,
    args: &ConsumedArgs,
    has_qty: bool,
) -> Result<i32, CommandError> {
    let loc = st.app.player_langs.resolve_for_player(player);
    let raw_id = get_arg_str(args, "id").unwrap_or_default();
    let Ok(id) = raw_id.trim().trim_start_matches('#').parse::<u64>() else {
        let msg = st.app.i18n.tr(&loc, "error.invalid_number", &[]);
        st.app.prefix().send(player, &msg);
        return Ok(0);
    };
    let qty = if has_qty {
        get_arg_i64(args, "qty").unwrap_or(1).max(1) as u32
    } else {
        u32::MAX
    };
    match st.orders.fill_order(server, player, id, qty).await {
        Ok(out) => {
            let net_s = st.ledger.format_money(out.net);
            let msg = st.app.i18n.tr(
                &loc,
                "orders.filled_self",
                &[
                    ("qty", &out.filled_qty.to_string()),
                    ("item", short_item_key(&out.item_key)),
                    ("amount", &net_s),
                ],
            );
            st.app.prefix().send(player, &msg);
        }
        Err(err) => send_market_error(&st.app, &st.ledger, player, &loc, &err),
    }
    Ok(1)
}

pub async fn open_market(
    st: &EcoState,
    server: &Server,
    player: &Player,
    tab: MarketTab,
    search: Option<String>,
) {
    let Some(gui) = st.app.gui() else {
        return;
    };
    let viewer = ExaUuid::from_wit(player.get_id());
    let locale = st.app.player_langs.resolve_for_player(player);
    let screen = MarketGuiScreen::new(
        Arc::clone(&st.app),
        Arc::clone(&st.ledger),
        Arc::clone(&st.mailbox),
        Arc::clone(&st.auction),
        Arc::clone(&st.orders),
        viewer,
        locale,
        tab,
        search,
    );
    gui.open(server, player, screen).await;
}

fn send_ledger_err_player(st: &EcoState, player: &Player, loc: &str, err: &LedgerError) {
    let msg = match err {
        LedgerError::InsufficientFunds { need, .. } => st.app.i18n.tr(
            loc,
            "error.insufficient_funds",
            &[("amount", &st.ledger.format_money(*need))],
        ),
        LedgerError::AccountFrozen => st.app.i18n.tr(loc, "error.account_frozen", &[]),
        LedgerError::MaxBalanceExceeded => st.app.i18n.tr(loc, "error.max_balance", &[]),
        LedgerError::PayDisabled => st.app.i18n.tr(loc, "cmd.pay.disabled", &[]),
        LedgerError::SameAccount => st.app.i18n.tr(loc, "cmd.pay.self", &[]),
        LedgerError::InvalidAmount => st.app.i18n.tr(loc, "error.invalid_amount", &[]),
        LedgerError::UnknownCurrency(cur) => {
            st.app
                .i18n
                .tr(loc, "error.unknown_currency", &[("currency", cur)])
        }
        other => st
            .app
            .i18n
            .tr(loc, "error.ledger", &[("reason", &other.to_string())]),
    };
    st.app.prefix().send(player, &msg);
}
