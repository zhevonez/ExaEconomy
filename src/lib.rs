#![forbid(unsafe_code)]

mod banknotes;
mod commands;
mod config;
mod ipc;
mod item_util;
mod ledger;
mod locales;
mod mailbox;
mod market;
mod market_gui;
mod shop;
mod trade;

use std::sync::{Arc, OnceLock};

use exa_core::prelude::*;
use pumpkin_plugin_api::events::{
    EntityDamageEvent, EventHandler, EventPriority, EventRef, PlayerDeathEvent,
    PlayerInteractEvent, PlayerJoinEvent, PlayerLeaveEvent,
};
use pumpkin_plugin_api::host::event::InteractAction;
use pumpkin_plugin_api::ipc::{IpcMessage, PluginId};
use pumpkin_plugin_api::permission::PermissionLevel;
use pumpkin_plugin_api::permissions::{FS_READ_DATA, FS_WRITE_DATA};
use pumpkin_plugin_api::{Context, Plugin, PluginMetadata, Server, register_plugin, scheduler};

use crate::banknotes::BanknoteService;
use crate::commands::{EcoState, handle_redeem_banknote, register_all_commands};
use crate::config::EconomyConfig;
use crate::ipc::build_ipc_router;
use crate::ledger::EconomyLedger;
use crate::locales::{EN_US, RU_RU};
use crate::mailbox::MailboxService;
use crate::market::{AuctionService, OfflineSummaryStore, OrderService};
use crate::shop::ShopService;
use crate::trade::TradeService;

const META: ExaMeta = ExaMeta {
    name: "ExaEconomy",
    version: env!("CARGO_PKG_VERSION"),
};

pub struct ExaEconomyPlugin {
    state: OnceLock<Arc<EcoState>>,
}

impl Plugin for ExaEconomyPlugin {
    fn new() -> Self {
        Self {
            state: OnceLock::new(),
        }
    }

    fn metadata(&self) -> PluginMetadata {
        PluginMetadata {
            name: META.name.into(),
            version: META.version.into(),
            authors: vec![
                "Exa Ecosystem".into(),
                "distrector".into(),
                "zhevonez".into(),
                "kaizu".into(),
            ],
            description: "Modular crash-safe economy suite for Pumpkin MC: Ledger (+PVault), P2P Trades, Server Shop, Buy-Now Auction House & Buy Orders".into(),
            dependencies: Vec::new(),
            permissions: vec![FS_READ_DATA.into(), FS_WRITE_DATA.into()],
        }
    }

    async fn on_load(&self, context: Context) -> pumpkin_plugin_api::Result<()> {
        let perms = PermRegistry::new(META.name);

        let app = ExaAppBuilder::<EconomyConfig>::new(META, |c| c.general.default_language.clone())
            .root_command("exaeconomy")
            .theme(ExaTheme::pumpkin())
            .info(
                "Modular crash-safe economy suite (Ledger, Trades, Shop, Auction & Buy Orders)",
                "Exa Ecosystem, distrector, zhevonez, kaizu",
            )
            .locales(&[("en_us", EN_US), ("ru_ru", RU_RU)])
            .prefix_from_config(|c| c.general.prefix.clone())
            .permissions([
                perms
                    .builder("use")
                    .description("Base ExaEconomy command access")
                    .default_allow(),
                perms
                    .builder("balance")
                    .description("View own balance")
                    .default_allow(),
                perms
                    .builder("balance.others")
                    .description("View other players' balances")
                    .default_allow(),
                perms
                    .builder("pay")
                    .description("Transfer currency to other players")
                    .default_allow(),
                perms
                    .builder("baltop")
                    .description("View richest players leaderboard")
                    .default_allow(),
                perms
                    .builder("trade")
                    .description("Use safe P2P trading")
                    .default_allow(),
                perms
                    .builder("shop")
                    .description("Browse and purchase from server shop")
                    .default_allow(),
                perms
                    .builder("sell")
                    .description("Sell items to server shop")
                    .default_allow(),
                perms
                    .builder("ah.use")
                    .description("Browse and buy on Auction House")
                    .default_allow(),
                perms
                    .builder("ah.sell")
                    .description("List items on Auction House")
                    .default_allow(),
                perms
                    .builder("orders.use")
                    .description("Browse and fill Buy Orders")
                    .default_allow(),
                perms
                    .builder("orders.create")
                    .description("Create Buy Orders with Escrow")
                    .default_allow(),
                perms
                    .builder("withdraw")
                    .description("Issue and redeem physical banknotes")
                    .default_allow(),
                perms
                    .builder("transactions")
                    .description("View personal transaction history")
                    .default_allow(),
                perms
                    .builder("currencies")
                    .description("View and transfer extra currencies")
                    .default_allow(),
                perms
                    .builder("tax.exempt")
                    .description("Exempt from transfer, trade, auction and order fees")
                    .default_op(PermissionLevel::Two),
                perms
                    .builder("admin")
                    .description("Full ExaEconomy administration")
                    .default_op(PermissionLevel::Two)
                    .child(META.name, "use", true)
                    .child(META.name, "balance", true)
                    .child(META.name, "balance.others", true)
                    .child(META.name, "pay", true)
                    .child(META.name, "baltop", true)
                    .child(META.name, "trade", true)
                    .child(META.name, "shop", true)
                    .child(META.name, "sell", true)
                    .child(META.name, "ah.use", true)
                    .child(META.name, "ah.sell", true)
                    .child(META.name, "orders.use", true)
                    .child(META.name, "orders.create", true)
                    .child(META.name, "withdraw", true)
                    .child(META.name, "transactions", true)
                    .child(META.name, "currencies", true)
                    .child(META.name, "tax.exempt", true),
            ])
            .with_gui()
            .init(&context)
            .map_err(|e| e.to_string())?;

        // Регистрируем динамические ноды из конфига (лимиты AH/Orders и множители продажи).
        let dynamic_perms = app.config.read(|c| {
            let mut list = Vec::new();
            for tier in &c.auction.limit_tiers {
                list.push(
                    perms
                        .builder(&format!("ah.limit.{tier}"))
                        .description(format!("Allows up to {tier} active auction listings"))
                        .default_deny(),
                );
            }
            for tier in &c.buy_orders.limit_tiers {
                list.push(
                    perms
                        .builder(&format!("orders.limit.{tier}"))
                        .description(format!("Allows up to {tier} active buy orders"))
                        .default_deny(),
                );
            }
            for (suffix, mult) in &c.shop.sell_multipliers {
                list.push(
                    perms
                        .builder(&format!("sell.multiplier.{suffix}"))
                        .description(format!("Server shop sell multiplier x{mult:.2}"))
                        .default_deny(),
                );
            }
            list
        });
        let _ = perms.register_all(&context, dynamic_perms);

        // Инфраструктура кэша имён игроков
        let name_cache = PlayerNameCache::load_default(Arc::clone(&app.fs));
        name_cache.register_events(&context);
        app.track_name_cache(&name_cache, Some(20 * 60));

        // Менеджер BossBar (глобальные бусты продажи в магазине)
        let bossbar = BossBarManager::new();
        bossbar.register_events(&context);

        // 1. Почта / хранилище возврата (всегда активна как safety net)
        let mailbox = MailboxService::open(Arc::clone(&app.fs), Arc::clone(&app.config));
        app.track_sharded(mailbox.store(), Some(20 * 30));

        // 2. Ядро экономики (Internal WAL + RankedIndex, либо PVault IPC + мультивалютность + казна)
        let ledger = EconomyLedger::open(Arc::clone(&app.fs), Arc::clone(&app.config));
        ledger.attach_mailbox(Arc::clone(&mailbox));
        ledger.register_autosave(&app);

        let modules = app.config.read(|c| c.modules.clone());

        // 2b. Физические банкноты (/withdraw, /redeem, ПКМ)
        let banknotes = BanknoteService::open(
            Arc::clone(&app.fs),
            Arc::clone(&app.config),
            Arc::clone(&ledger),
            Arc::clone(&mailbox),
            Arc::clone(&app.i18n),
        );
        if modules.banknotes {
            banknotes.register_autosave(&app);
        }

        // 2c. Оффлайн-сводки продаж аукциона и ордеров
        let offline_summaries = OfflineSummaryStore::open(Arc::clone(&app.fs));
        offline_summaries.register_autosave(&app);

        // 3. Серверный магазин + динамические цены + товары дня + бусты продажи
        let shop = ShopService::open(
            Arc::clone(&app.fs),
            Arc::clone(&app.config),
            Arc::clone(&ledger),
            Arc::clone(&mailbox),
            Arc::clone(&bossbar),
            Arc::clone(&app.i18n),
            Arc::clone(&app.player_langs),
            app.perms,
        );
        if modules.shop {
            shop.register_tasks(&app);
        }

        // 4. Безопасные P2P-трейды + crash-escrow
        let trade = TradeService::open(
            Arc::clone(&app),
            Arc::clone(&ledger),
            Arc::clone(&mailbox),
        );

        // 5. Аукцион Buy-Now + Биржа заказов на скупку
        let auction = AuctionService::open(
            Arc::clone(&app),
            Arc::clone(&ledger),
            Arc::clone(&mailbox),
            Arc::clone(&offline_summaries),
        );
        let orders = OrderService::open(
            Arc::clone(&app),
            Arc::clone(&ledger),
            Arc::clone(&mailbox),
            Arc::clone(&offline_summaries),
        );
        if modules.auction {
            auction.register_autosave(&app);
        }
        if modules.buy_orders {
            orders.register_autosave(&app);
        }

        // Фоновая очистка просроченных лотов и заказов раз в 30 секунд (600 тиков)
        if modules.auction || modules.buy_orders {
            let ah_sweep = Arc::clone(&auction);
            let ord_sweep = Arc::clone(&orders);
            let run_ah = modules.auction;
            let run_ord = modules.buy_orders;
            app.track_autosave(AutoSaveHandle::from_task_id(
                scheduler::schedule_repeating_task(20 * 30, 20 * 30, move |server| {
                    let ah = Arc::clone(&ah_sweep);
                    let ord = Arc::clone(&ord_sweep);
                    async move {
                        if run_ah {
                            let _ = ah.expire_sweep(&server);
                        }
                        if run_ord {
                            let _ = ord.expire_sweep(&server).await;
                        }
                    }
                }),
            ));
        }

        // Публичный IPC v2 роутер для сторонних плагинов
        let cfg_for_ipc = Arc::clone(&app.config);
        let ipc_router = build_ipc_router(
            Arc::clone(&ledger),
            Arc::clone(&mailbox),
            Arc::new(move || cfg_for_ipc.read(|c| c.ledger.pay_tax_percent)),
        );

        let state = Arc::new(EcoState {
            app: Arc::clone(&app),
            name_cache,
            bossbar,
            ledger,
            mailbox,
            banknotes,
            offline_summaries,
            shop,
            trade,
            auction,
            orders,
            ipc_router,
            pending_pay: PendingMap::new(),
            pay_cooldowns: CooldownMap::new(),
        });
        let _ = self.state.set(Arc::clone(&state));

        // События при входе: активный BossBar буста, оффлайн-сводка продаж, уведомление о почте
        context.register_event_handler::<PlayerJoinEvent, _>(
            JoinMailboxHandler(Arc::clone(&state)),
            EventPriority::Normal,
            false,
        );

        // Обналичивание физических банкнот по ПКМ (только если модуль banknotes включён)
        if modules.banknotes {
            context.register_event_handler::<PlayerInteractEvent, _>(
                BanknoteInteractHandler(Arc::clone(&state)),
                EventPriority::Normal,
                true,
            );
        }

        // События защиты P2P-трейдов (только если модуль trade включён)
        if modules.trade {
            context.register_event_handler::<PlayerDeathEvent, _>(
                TradeDeathHandler(Arc::clone(&state)),
                EventPriority::Normal,
                false,
            );
            context.register_event_handler::<EntityDamageEvent, _>(
                TradeDamageHandler(Arc::clone(&state)),
                EventPriority::Normal,
                false,
            );
            context.register_event_handler::<PlayerLeaveEvent, _>(
                TradeLeaveHandler(Arc::clone(&state)),
                EventPriority::Normal,
                false,
            );
        }

        // Команды
        register_all_commands(&context, Arc::clone(&state)).await;

        tracing::info!(
            plugin = META.name,
            version = META.version,
            backend = state.ledger.backend_name(),
            "ExaEconomy loaded successfully"
        );
        Ok(())
    }

    async fn on_unload(&self, _context: Context) -> pumpkin_plugin_api::Result<()> {
        if let Some(st) = self.state.get() {
            // Сначала возвращаем предметы активных трейдов в Mailbox, затем сбрасываем все хранилища.
            st.trade.shutdown_all();
            st.bossbar.shutdown().await;
            st.banknotes.flush();
            st.offline_summaries.flush();
            let _ = st.mailbox.flush_all();
            let _ = st.ledger.flush_all();
            st.app.shutdown();
        }
        Ok(())
    }

    async fn handle_ipc_message(
        &self,
        sender: PluginId,
        message: IpcMessage,
    ) -> Result<IpcMessage, String> {
        let Some(st) = self.state.get() else {
            return Err("ExaEconomy not initialized".to_owned());
        };
        if !st.app.config.read(|c| c.modules.ipc_server) {
            return Err("ExaEconomy IPC server is disabled in config.json".to_owned());
        }
        st.ipc_router.dispatch(sender, message).await
    }
}

struct JoinMailboxHandler(Arc<EcoState>);

impl EventHandler<PlayerJoinEvent> for JoinMailboxHandler {
    async fn handle(&self, server: Server, event: EventRef<'_, PlayerJoinEvent>) {
        let Ok(ev) = event.get() else {
            return;
        };
        let uuid = ExaUuid::from_wit(ev.player.get_id());
        let loc = self.0.app.player_langs.resolve_for_player(&ev.player);

        // 1. Показываем активный BossBar глобального буста продажи (если запущен).
        self.0.shop.on_player_join_boost(&server, uuid).await;

        // 2. Оффлайн-сводка продаж на аукционе и исполненных заказов на скупку.
        if let Some(summary) = self.0.offline_summaries.take(uuid) {
            let hdr = self.0.app.i18n.tr(&loc, "market.offline.header", &[]);
            self.0.app.prefix().send(&ev.player, &hdr);
            if summary.ah_sold_count > 0 {
                let earned = self.0.ledger.format_money(summary.ah_earned);
                let line = self.0.app.i18n.tr(
                    &loc,
                    "market.offline.ah",
                    &[
                        ("count", &summary.ah_sold_count.to_string()),
                        ("earned", &earned),
                    ],
                );
                ev.player
                    .send_system_message(legacy(&format!("  {line}")), false);
            }
            if summary.order_fills_count > 0 {
                let line = self.0.app.i18n.tr(
                    &loc,
                    "market.offline.orders",
                    &[
                        ("count", &summary.order_fills_count.to_string()),
                        ("items", &summary.order_items_received.to_string()),
                    ],
                );
                ev.player
                    .send_system_message(legacy(&format!("  {line}")), false);
            }
        }

        // 3. Уведомление о посылках в почте.
        if !self.0.app.config.read(|c| c.mailbox.notify_on_join) {
            return;
        }
        let count = self.0.mailbox.count(uuid);
        if count == 0 {
            return;
        }
        let msg = self
            .0
            .app
            .i18n
            .tr(&loc, "mail.join_notify", &[("count", &count.to_string())]);
        let btn = self.0.app.i18n.tr(&loc, "mail.join_btn", &[]);
        let comp = self
            .0
            .app
            .prefix()
            .legacy(&msg)
            .add_child(legacy(" "))
            .add_child(clickable_command(&btn, "/exaeconomy mailbox", false, None));
        ev.player.send_system_message(comp, false);
    }
}

struct BanknoteInteractHandler(Arc<EcoState>);

impl EventHandler<PlayerInteractEvent> for BanknoteInteractHandler {
    async fn handle(&self, _server: Server, event: EventRef<'_, PlayerInteractEvent>) {
        let Ok(mut ev) = event.get() else {
            return;
        };
        if ev.cancelled {
            return;
        }
        if !matches!(
            ev.action,
            InteractAction::RightClickAir | InteractAction::RightClickBlock
        ) {
            return;
        }
        let pinv = ev.player.get_inventory();
        let Some(hand) = pinv.get_main_hand() else {
            return;
        };
        if self.0.banknotes.note_id_of(&hand).await.is_none() {
            return;
        }
        handle_redeem_banknote(&self.0, &ev.player).await;
        ev.cancelled = true;
        let _ = event.set(ev);
    }
}

struct TradeDeathHandler(Arc<EcoState>);

impl EventHandler<PlayerDeathEvent> for TradeDeathHandler {
    async fn handle(&self, server: Server, event: EventRef<'_, PlayerDeathEvent>) {
        let Ok(ev) = event.get() else {
            return;
        };
        let uuid = ExaUuid::from_wit(ev.player.get_id());
        if self.0.trade.is_in_trade(uuid) {
            self.0
                .trade
                .cancel_player_trade(&server, uuid, "trade.cancelled.death")
                .await;
        }
    }
}

struct TradeDamageHandler(Arc<EcoState>);

impl EventHandler<EntityDamageEvent> for TradeDamageHandler {
    async fn handle(&self, server: Server, event: EventRef<'_, EntityDamageEvent>) {
        if !self.0.app.config.read(|c| c.trade.cancel_on_damage) {
            return;
        }
        let Ok(ev) = event.get() else {
            return;
        };
        if ev.cancelled || ev.damage <= 0.0 {
            return;
        }
        let Some(entity) = ev.target_world.get_entity_by_id(ev.entity_id) else {
            return;
        };
        let uuid = ExaUuid::from_wit(entity.get_uuid());
        if self.0.trade.is_in_trade(uuid) {
            self.0
                .trade
                .cancel_player_trade(&server, uuid, "trade.cancelled.damage")
                .await;
        }
    }
}

struct TradeLeaveHandler(Arc<EcoState>);

impl EventHandler<PlayerLeaveEvent> for TradeLeaveHandler {
    async fn handle(&self, server: Server, event: EventRef<'_, PlayerLeaveEvent>) {
        let Ok(ev) = event.get() else {
            return;
        };
        let uuid = ExaUuid::from_wit(ev.player.get_id());
        self.0.trade.on_player_leave(&server, uuid).await;
    }
}

register_plugin!(ExaEconomyPlugin);
