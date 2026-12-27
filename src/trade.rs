use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use exa_core::prelude::*;
use pumpkin_plugin_api::common::ClickType;
use pumpkin_plugin_api::player::Player;
use pumpkin_plugin_api::{Screen, Server, TextComponent};
use serde::{Deserialize, Serialize};

use crate::config::EconomyConfig;
use crate::ledger::EconomyLedger;
use crate::mailbox::{MailSource, MailboxService};

/// 16 слотов предложения игрока слева (4×4).
const MY_OFFER_SLOTS: [u32; 16] = [
    0, 1, 2, 3, 9, 10, 11, 12, 18, 19, 20, 21, 27, 28, 29, 30,
];

/// 16 слотов предложения партнёра справа (4×4).
const PARTNER_OFFER_SLOTS: [u32; 16] = [
    5, 6, 7, 8, 14, 15, 16, 17, 23, 24, 25, 26, 32, 33, 34, 35,
];

const DIVIDER_SLOTS: [u32; 6] = [4, 13, 22, 31, 40, 49];

const SLOT_MONEY_SUB: u32 = 36;
const SLOT_MY_MONEY: u32 = 37;
const SLOT_MONEY_ADD: u32 = 38;
const SLOT_MONEY_CUSTOM: u32 = 39;
const SLOT_PARTNER_MONEY: u32 = 41;

const SLOT_CANCEL: u32 = 45;
const SLOT_MY_READY: u32 = 48;
const SLOT_PARTNER_READY: u32 = 50;

const STEP_NORMAL: i64 = 100;
const STEP_SHIFT: i64 = 1000;

#[derive(Debug, Clone)]
pub struct TradeRequest {
    pub from_uuid: ExaUuid,
    pub from_name: String,
    #[allow(dead_code)]
    pub to_uuid: ExaUuid,
    pub to_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradePhase {
    Editing,
    Countdown { remaining_secs: u64 },
    Finalizing,
    Finished,
}

#[derive(Debug, Clone, Default)]
struct TradeSide {
    uuid: ExaUuid,
    name: String,
    items: Vec<Option<ItemSnapshot>>,
    money: Money,
    ready: bool,
    awaiting_prompt: bool,
}

impl TradeSide {
    fn new(uuid: ExaUuid, name: String) -> Self {
        Self {
            uuid,
            name,
            items: vec![None; MY_OFFER_SLOTS.len()],
            money: Money::ZERO,
            ready: false,
            awaiting_prompt: false,
        }
    }

    fn first_free_slot(&self) -> Option<usize> {
        self.items.iter().position(Option::is_none)
    }

    fn item_count(&self) -> usize {
        self.items.iter().filter(|s| s.is_some()).count()
    }

    fn collect_items(&self) -> Vec<ItemSnapshot> {
        self.items.iter().flatten().cloned().collect()
    }
}

struct TradeSession {
    id: u64,
    a: TradeSide,
    b: TradeSide,
    phase: TradePhase,
    last_countdown_tick: Instant,
}

impl TradeSession {
    fn side_mut(&mut self, who: ExaUuid) -> Option<&mut TradeSide> {
        if self.a.uuid == who {
            Some(&mut self.a)
        } else if self.b.uuid == who {
            Some(&mut self.b)
        } else {
            None
        }
    }

    fn partner_uuid(&self, who: ExaUuid) -> Option<ExaUuid> {
        if self.a.uuid == who {
            Some(self.b.uuid)
        } else if self.b.uuid == who {
            Some(self.a.uuid)
        } else {
            None
        }
    }

    /// Мгновенный сброс готовности обеих сторон и прерывание обратного отсчёта при ЛЮБОЙ правке.
    fn reset_ready(&mut self) {
        self.a.ready = false;
        self.b.ready = false;
        if matches!(self.phase, TradePhase::Countdown { .. }) {
            self.phase = TradePhase::Editing;
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TradeEscrowEntry {
    session_id: u64,
    a_uuid: ExaUuid,
    a_items: Vec<ItemSnapshot>,
    b_uuid: ExaUuid,
    b_items: Vec<ItemSnapshot>,
    #[serde(default)]
    delivering: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct TradeEscrowStore {
    sessions: Vec<TradeEscrowEntry>,
}

/// Сервис безопасных P2P-трейдов (`/trade`) с 6×9 GUI, двухфазным подтверждением и crash-escrow.
pub struct TradeService {
    app: Arc<ExaApp<EconomyConfig>>,
    ledger: Arc<EconomyLedger>,
    mailbox: Arc<MailboxService>,
    /// Ключ: `(from, to)` -> активный запрос.
    requests: PendingMap<(ExaUuid, ExaUuid), TradeRequest>,
    /// Последний входящий отправитель для быстрого `/trade accept` без аргумента.
    last_incoming: RwLock<HashMap<ExaUuid, ExaUuid>>,
    /// Игроки, отключившие входящие запросы (`/trade toggle`).
    disabled_players: RwLock<HashSet<ExaUuid>>,
    /// Активные сессии: `session_id -> TradeSession`.
    sessions: Mutex<HashMap<u64, TradeSession>>,
    /// Быстрый индекс `player_uuid -> session_id`.
    player_session: RwLock<HashMap<ExaUuid, u64>>,
    escrow: Arc<DirtyStore<TradeEscrowStore>>,
    next_session_id: AtomicU64,
}

impl TradeService {
    #[must_use]
    pub fn open(
        app: Arc<ExaApp<EconomyConfig>>,
        ledger: Arc<EconomyLedger>,
        mailbox: Arc<MailboxService>,
    ) -> Arc<Self> {
        let escrow = DirtyStore::<TradeEscrowStore>::load(
            Arc::clone(&app.fs),
            "market/trade_escrow.bin",
            StorageFormat::Binary,
        );

        // Crash recovery:
        // - `delivering == false`: возвращаем предметы исходным владельцам;
        // - `delivering == true`: доставляем предметы новым получателям (`a_items -> a_uuid`, `b_items -> b_uuid`).
        let orphaned = escrow.mutate(|st| std::mem::take(&mut st.sessions));
        if !orphaned.is_empty() {
            let mut restored = 0usize;
            for entry in orphaned {
                let note = if entry.delivering {
                    format!("crash recovery trade #{} delivery", entry.session_id)
                } else {
                    format!("crash recovery trade #{}", entry.session_id)
                };
                for item in entry.a_items {
                    let _ = mailbox.deliver_item(
                        entry.a_uuid,
                        item,
                        MailSource::TradeReturn,
                        note.clone(),
                    );
                    restored += 1;
                }
                for item in entry.b_items {
                    let _ = mailbox.deliver_item(
                        entry.b_uuid,
                        item,
                        MailSource::TradeReturn,
                        note.clone(),
                    );
                    restored += 1;
                }
            }
            let _ = escrow.flush();
            tracing::warn!(
                plugin = "ExaEconomy",
                restored_items = restored,
                "recovered orphaned P2P trade items into player mailboxes"
            );
        }

        Arc::new(Self {
            app,
            ledger,
            mailbox,
            requests: PendingMap::new(),
            last_incoming: RwLock::new(HashMap::new()),
            disabled_players: RwLock::new(HashSet::new()),
            sessions: Mutex::new(HashMap::new()),
            player_session: RwLock::new(HashMap::new()),
            escrow,
            next_session_id: AtomicU64::new(unix_timestamp_secs().saturating_mul(1000).max(1)),
        })
    }

    #[must_use]
    pub fn is_in_trade(&self, uuid: ExaUuid) -> bool {
        self.player_session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&uuid)
    }

    pub fn toggle_requests(&self, uuid: ExaUuid) -> bool {
        let mut set = self
            .disabled_players
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if set.contains(&uuid) {
            set.remove(&uuid);
            true
        } else {
            set.insert(uuid);
            false
        }
    }

    #[must_use]
    pub fn is_accepting_requests(&self, uuid: ExaUuid) -> bool {
        !self
            .disabled_players
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&uuid)
    }

    fn check_proximity(&self, a: &Player, b: &Player) -> Result<(), &'static str> {
        let (max_dist, cross_world) = self
            .app
            .config
            .read(|c| (c.trade.max_distance, c.trade.cross_world));

        let world_a = a.get_world().get_name();
        let world_b = b.get_world().get_name();
        if !cross_world && world_a != world_b {
            return Err("trade.err.different_world");
        }

        if max_dist > 0.0 && world_a == world_b {
            let pa = a.get_position();
            let pb = b.get_position();
            let dx = pa.0 - pb.0;
            let dy = pa.1 - pb.1;
            let dz = pa.2 - pb.2;
            let dist_sq = dx * dx + dy * dy + dz * dz;
            if dist_sq > max_dist * max_dist {
                return Err("trade.err.too_far");
            }
        }
        Ok(())
    }

    /// Отправляет запрос на обмен игроку `target` (или принимает встречный запрос, если он уже висит).
    pub async fn send_request(self: &Arc<Self>, server: &Server, from: &Player, target: &Player) {
        let from_uuid = ExaUuid::from_wit(from.get_id());
        let to_uuid = ExaUuid::from_wit(target.get_id());
        let from_locale = self.app.player_langs.resolve_for_player(from);
        let to_locale = self.app.player_langs.resolve_for_player(target);
        let prefix = self.app.prefix();

        if from_uuid == to_uuid {
            let msg = self.app.i18n.tr(&from_locale, "trade.err.self", &[]);
            prefix.send(from, &msg);
            return;
        }
        if self.is_in_trade(from_uuid) {
            let msg = self.app.i18n.tr(&from_locale, "trade.err.already_in_trade", &[]);
            prefix.send(from, &msg);
            return;
        }
        if self.is_in_trade(to_uuid) {
            let target_name = target.get_name();
            let msg = self.app.i18n.tr(
                &from_locale,
                "trade.err.target_busy",
                &[("player", &target_name)],
            );
            prefix.send(from, &msg);
            return;
        }
        if !self.is_accepting_requests(to_uuid) {
            let target_name = target.get_name();
            let msg = self.app.i18n.tr(
                &from_locale,
                "trade.err.target_disabled",
                &[("player", &target_name)],
            );
            prefix.send(from, &msg);
            return;
        }
        if let Err(err_key) = self.check_proximity(from, target) {
            let max_d = self.app.config.read(|c| c.trade.max_distance as u64).to_string();
            let msg = self.app.i18n.tr(&from_locale, err_key, &[("distance", &max_d)]);
            prefix.send(from, &msg);
            return;
        }

        // Если цель уже отправила нам запрос — автоматически принимаем!
        if self.requests.take_valid(&(to_uuid, from_uuid)).is_some() {
            self.start_session(server, target, from).await;
            return;
        }

        if self.requests.contains_valid(&(from_uuid, to_uuid)) {
            let target_name = target.get_name();
            let msg = self.app.i18n.tr(
                &from_locale,
                "trade.err.already_sent",
                &[("player", &target_name)],
            );
            prefix.send(from, &msg);
            return;
        }

        let timeout_secs = self.app.config.read(|c| c.trade.request_timeout_secs.max(5));
        let from_name = from.get_name();
        let to_name = target.get_name();

        self.requests.insert_ttl(
            (from_uuid, to_uuid),
            TradeRequest {
                from_uuid,
                from_name: from_name.clone(),
                to_uuid,
                to_name: to_name.clone(),
            },
            Duration::from_secs(timeout_secs),
        );
        self.last_incoming
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(to_uuid, from_uuid);

        let secs_s = timeout_secs.to_string();
        let sent_msg = self.app.i18n.tr(
            &from_locale,
            "trade.req.sent",
            &[("player", &to_name), ("seconds", &secs_s)],
        );
        prefix.send(from, &sent_msg);

        let recv_msg = self.app.i18n.tr(
            &to_locale,
            "trade.req.received",
            &[("player", &from_name), ("seconds", &secs_s)],
        );
        let accept_btn = self.app.i18n.tr(&to_locale, "trade.req.btn_accept", &[]);
        let deny_btn = self.app.i18n.tr(&to_locale, "trade.req.btn_deny", &[]);
        let comp = prefix
            .legacy(&recv_msg)
            .add_child(legacy(" "))
            .add_child(clickable_command(
                &accept_btn,
                &format!("/trade accept {from_name}"),
                false,
                None,
            ))
            .add_child(legacy(" "))
            .add_child(clickable_command(
                &deny_btn,
                &format!("/trade deny {from_name}"),
                false,
                None,
            ));
        target.send_system_message(comp, false);
    }

    pub async fn accept_request(
        self: &Arc<Self>,
        server: &Server,
        receiver: &Player,
        sender_name_opt: Option<&str>,
    ) {
        let to_uuid = ExaUuid::from_wit(receiver.get_id());
        let locale = self.app.player_langs.resolve_for_player(receiver);
        let prefix = self.app.prefix();

        let from_uuid = if let Some(name) = sender_name_opt {
            match server.get_player_by_name(name) {
                Some(p) => ExaUuid::from_wit(p.get_id()),
                None => {
                    let msg = self
                        .app
                        .i18n
                        .tr(&locale, "error.player_offline", &[("player", name)]);
                    prefix.send(receiver, &msg);
                    return;
                }
            }
        } else {
            match self
                .last_incoming
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&to_uuid)
                .copied()
            {
                Some(u) => u,
                None => {
                    let msg = self.app.i18n.tr(&locale, "trade.err.no_pending", &[]);
                    prefix.send(receiver, &msg);
                    return;
                }
            }
        };

        let Some(req) = self.requests.take_valid(&(from_uuid, to_uuid)) else {
            let msg = self.app.i18n.tr(&locale, "trade.err.no_pending", &[]);
            prefix.send(receiver, &msg);
            return;
        };

        let Some(sender_player) = server.get_player_by_uuid(req.from_uuid.to_wit()) else {
            let msg = self
                .app
                .i18n
                .tr(&locale, "error.player_offline", &[("player", &req.from_name)]);
            prefix.send(receiver, &msg);
            return;
        };

        if self.is_in_trade(to_uuid) || self.is_in_trade(req.from_uuid) {
            let msg = self.app.i18n.tr(&locale, "trade.err.already_in_trade", &[]);
            prefix.send(receiver, &msg);
            return;
        }
        if let Err(err_key) = self.check_proximity(&sender_player, receiver) {
            let max_d = self.app.config.read(|c| c.trade.max_distance as u64).to_string();
            let msg = self.app.i18n.tr(&locale, err_key, &[("distance", &max_d)]);
            prefix.send(receiver, &msg);
            return;
        }

        self.start_session(server, &sender_player, receiver).await;
    }

    pub fn deny_request(&self, server: &Server, receiver: &Player, sender_name_opt: Option<&str>) {
        let to_uuid = ExaUuid::from_wit(receiver.get_id());
        let locale = self.app.player_langs.resolve_for_player(receiver);
        let prefix = self.app.prefix();

        let from_uuid = if let Some(name) = sender_name_opt {
            server
                .get_player_by_name(name)
                .map(|p| ExaUuid::from_wit(p.get_id()))
        } else {
            self.last_incoming
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&to_uuid)
                .copied()
        };

        let Some(from_uuid) = from_uuid else {
            let msg = self.app.i18n.tr(&locale, "trade.err.no_pending", &[]);
            prefix.send(receiver, &msg);
            return;
        };

        let Some(req) = self.requests.take_valid(&(from_uuid, to_uuid)) else {
            let msg = self.app.i18n.tr(&locale, "trade.err.no_pending", &[]);
            prefix.send(receiver, &msg);
            return;
        };

        let deny_msg = self
            .app
            .i18n
            .tr(&locale, "trade.req.denied_self", &[("player", &req.from_name)]);
        prefix.send(receiver, &deny_msg);

        if let Some(sender_p) = server.get_player_by_uuid(req.from_uuid.to_wit()) {
            let s_loc = self.app.player_langs.resolve_for_player(&sender_p);
            let s_msg = self
                .app
                .i18n
                .tr(&s_loc, "trade.req.denied_other", &[("player", &req.to_name)]);
            prefix.send(&sender_p, &s_msg);
        }
    }

    async fn start_session(self: &Arc<Self>, server: &Server, player_a: &Player, player_b: &Player) {
        let a_uuid = ExaUuid::from_wit(player_a.get_id());
        let b_uuid = ExaUuid::from_wit(player_b.get_id());
        let session_id = self.next_session_id.fetch_add(1, Ordering::SeqCst);

        let session = TradeSession {
            id: session_id,
            a: TradeSide::new(a_uuid, player_a.get_name()),
            b: TradeSide::new(b_uuid, player_b.get_name()),
            phase: TradePhase::Editing,
            last_countdown_tick: Instant::now(),
        };

        {
            let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            map.insert(session_id, session);
        }
        {
            let mut idx = self
                .player_session
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            idx.insert(a_uuid, session_id);
            idx.insert(b_uuid, session_id);
        }

        if let Some(gui) = self.app.gui() {
            let screen_a = TradeGuiScreen {
                service: Arc::clone(self),
                session_id,
                viewer: a_uuid,
                locale: self.app.player_langs.resolve_for_player(player_a),
            };
            let screen_b = TradeGuiScreen {
                service: Arc::clone(self),
                session_id,
                viewer: b_uuid,
                locale: self.app.player_langs.resolve_for_player(player_b),
            };
            gui.open(server, player_a, screen_a).await;
            gui.open(server, player_b, screen_b).await;
        }
    }

    fn sync_escrow_for(
        &self,
        session_id: u64,
        a_uuid: ExaUuid,
        a_items: Vec<ItemSnapshot>,
        b_uuid: ExaUuid,
        b_items: Vec<ItemSnapshot>,
        delivering: bool,
    ) {
        self.escrow.mutate(|st| {
            st.sessions.retain(|e| e.session_id != session_id);
            if !a_items.is_empty() || !b_items.is_empty() {
                st.sessions.push(TradeEscrowEntry {
                    session_id,
                    a_uuid,
                    a_items,
                    b_uuid,
                    b_items,
                    delivering,
                });
            }
        });
        let _ = self.escrow.flush();
    }

    fn remove_escrow(&self, session_id: u64) {
        self.escrow.mutate(|st| {
            st.sessions.retain(|e| e.session_id != session_id);
        });
        let _ = self.escrow.flush();
    }

    async fn refresh_both(&self, server: &Server, a_uuid: ExaUuid, b_uuid: ExaUuid) {
        if let Some(gui) = self.app.gui() {
            gui.refresh(server, a_uuid).await;
            gui.refresh(server, b_uuid).await;
        }
    }

    /// Обрабатывает выход игрока с сервера (включая выход во время чат-промпта ввода суммы, когда GUI закрыто).
    pub async fn on_player_leave(&self, server: &Server, uuid: ExaUuid) {
        self.last_incoming
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&uuid);
        if self.is_in_trade(uuid) {
            self.cancel_player_trade(server, uuid, "trade.cancelled.disconnect")
                .await;
        }
    }

    /// Отменяет активный трейд игрока (если он есть), возвращая все предметы владельцам и закрывая оба окна.
    pub async fn cancel_player_trade(&self, server: &Server, uuid: ExaUuid, reason_key: &str) {
        let session_id = self
            .player_session
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&uuid)
            .copied();
        let Some(session_id) = session_id else {
            return;
        };
        self.cancel_session(server, session_id, reason_key).await;
    }

    async fn cancel_session(&self, server: &Server, session_id: u64, reason_key: &str) {
        let removed = {
            let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            match map.get(&session_id) {
                Some(s) if matches!(s.phase, TradePhase::Finalizing | TradePhase::Finished) => {
                    return;
                }
                None => return,
                _ => {}
            }
            map.remove(&session_id)
        };
        let Some(session) = removed else {
            return;
        };

        let a_uuid = session.a.uuid;
        let b_uuid = session.b.uuid;
        {
            let mut idx = self
                .player_session
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            idx.remove(&a_uuid);
            idx.remove(&b_uuid);
        }

        // Закрываем окна и отменяем возможные активные чат-промпты.
        if let Some(gui) = self.app.gui() {
            let _ = gui.close_player(server, a_uuid).await;
            let _ = gui.close_player(server, b_uuid).await;
            gui.prompts()
                .cancel(a_uuid, None, PromptCancelReason::Replaced)
                .await;
            gui.prompts()
                .cancel(b_uuid, None, PromptCancelReason::Replaced)
                .await;
        }

        // Возвращаем предметы владельцам (в инвентарь, либо гарантированно в Mailbox).
        let a_items = session.a.collect_items();
        let b_items = session.b.collect_items();
        self.return_items_safely(server, a_uuid, &a_items, session_id).await;
        self.return_items_safely(server, b_uuid, &b_items, session_id).await;
        self.remove_escrow(session_id);

        let prefix = self.app.prefix();
        for u in [a_uuid, b_uuid] {
            if let Some(p) = server.get_player_by_uuid(u.to_wit()) {
                let loc = self.app.player_langs.resolve_for_player(&p);
                let msg = self.app.i18n.tr(&loc, reason_key, &[]);
                prefix.send(&p, &msg);
            }
        }
    }

    async fn return_items_safely(
        &self,
        server: &Server,
        owner: ExaUuid,
        items: &[ItemSnapshot],
        session_id: u64,
    ) {
        if items.is_empty() {
            return;
        }
        let note = format!("trade #{session_id} returned");
        if let Some(player) = server.get_player_by_uuid(owner.to_wit()) {
            for snap in items {
                let _ = self
                    .mailbox
                    .give_or_mail(&player, snap, MailSource::TradeReturn, note.clone())
                    .await;
            }
        } else {
            for snap in items {
                let _ = self.mailbox.deliver_item(
                    owner,
                    snap.clone(),
                    MailSource::TradeReturn,
                    note.clone(),
                );
            }
        }
    }

    /// Атомарно завершает трейд: перевод дельты денег (WAL) -> обмен предметами (инвентарь или Mailbox).
    async fn finalize_session(&self, server: &Server, session_id: u64) {
        let snapshot = {
            let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(sess) = map.get_mut(&session_id) else {
                return;
            };
            if !matches!(sess.phase, TradePhase::Countdown { remaining_secs: 0 }) {
                return;
            }
            sess.phase = TradePhase::Finalizing;
            (
                sess.a.uuid,
                sess.a.name.clone(),
                sess.a.collect_items(),
                sess.a.money,
                sess.b.uuid,
                sess.b.name.clone(),
                sess.b.collect_items(),
                sess.b.money,
            )
        };

        let (a_uuid, a_name, a_items, a_money, b_uuid, b_name, b_items, b_money) = snapshot;

        // Проверяем онлайн-статус и дистанцию непосредственно перед коммитом.
        let (Some(player_a), Some(player_b)) = (
            server.get_player_by_uuid(a_uuid.to_wit()),
            server.get_player_by_uuid(b_uuid.to_wit()),
        ) else {
            self.revert_finalizing_and_cancel(server, session_id, "trade.cancelled.disconnect")
                .await;
            return;
        };

        if let Err(err_key) = self.check_proximity(&player_a, &player_b) {
            self.revert_finalizing_and_cancel(server, session_id, err_key)
                .await;
            return;
        }

        // Проверяем заморозку и переводим чистую разницу валют (если не равны).
        let tax_pct = self.app.config.read(|c| c.trade.tax_percent);
        let mut fee_paid = Money::ZERO;
        if a_money != b_money {
            let (payer, payee, delta, payer_player) = if a_money > b_money {
                (
                    a_uuid,
                    b_uuid,
                    a_money.saturating_sub(b_money),
                    &player_a,
                )
            } else {
                (
                    b_uuid,
                    a_uuid,
                    b_money.saturating_sub(a_money),
                    &player_b,
                )
            };

            let effective_tax = if payer_player
                .has_permission(self.app.perms.node("tax.exempt"))
                .await
            {
                0.0
            } else {
                tax_pct
            };

            match self
                .ledger
                .transfer_with_fee(
                    payer,
                    payee,
                    delta,
                    effective_tax,
                    false,
                    format!("trade #{session_id} ({a_name} <-> {b_name})"),
                )
                .await
            {
                Ok(receipt) => {
                    fee_paid = receipt.fee;
                }
                Err(err) => {
                    // Откатываем в Editing и сбрасываем готовность (деньги могли потратить в другом месте).
                    {
                        let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
                        if let Some(sess) = map.get_mut(&session_id) {
                            sess.phase = TradePhase::Editing;
                            sess.reset_ready();
                        }
                    }
                    let prefix = self.app.prefix();
                    let err_txt = err.to_string();
                    for p in [&player_a, &player_b] {
                        let loc = self.app.player_langs.resolve_for_player(p);
                        let msg = self.app.i18n.tr(
                            &loc,
                            "trade.err.money_failed",
                            &[("reason", &err_txt)],
                        );
                        prefix.send(p, &msg);
                    }
                    self.refresh_both(server, a_uuid, b_uuid).await;
                    return;
                }
            }
        }

        // Commit point: помечаем сессию завершённой и переводим escrow в фазу `delivering = true`
        // (получатель A ждёт `b_items`, получатель B ждёт `a_items`), чтобы краш во время выдачи не потерял вещи.
        self.sync_escrow_for(
            session_id,
            a_uuid,
            b_items.clone(),
            b_uuid,
            a_items.clone(),
            true,
        );
        {
            let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(sess) = map.get_mut(&session_id) {
                sess.phase = TradePhase::Finished;
            }
            map.remove(&session_id);
        }
        {
            let mut idx = self
                .player_session
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            idx.remove(&a_uuid);
            idx.remove(&b_uuid);
        }

        if let Some(gui) = self.app.gui() {
            let _ = gui.close_player(server, a_uuid).await;
            let _ = gui.close_player(server, b_uuid).await;
        }

        // Выдаём предметы: A получает b_items, B получает a_items (переполнение -> Mailbox).
        let mut a_mailed = false;
        for snap in &b_items {
            if let Ok(in_inv) = self
                .mailbox
                .give_or_mail(
                    &player_a,
                    snap,
                    MailSource::TradeReturn,
                    format!("trade #{session_id} with {b_name}"),
                )
                .await
                && !in_inv
            {
                a_mailed = true;
            }
        }
        // Сторона A получила все предметы — обновляем escrow, оставляя только невыданную сторону B.
        if !b_items.is_empty() && !a_items.is_empty() {
            self.sync_escrow_for(session_id, a_uuid, Vec::new(), b_uuid, a_items.clone(), true);
        }

        let mut b_mailed = false;
        for snap in &a_items {
            if let Ok(in_inv) = self
                .mailbox
                .give_or_mail(
                    &player_b,
                    snap,
                    MailSource::TradeReturn,
                    format!("trade #{session_id} with {a_name}"),
                )
                .await
                && !in_inv
            {
                b_mailed = true;
            }
        }
        // Удаляем escrow только ПОСЛЕ завершения доставки обеим сторонам.
        self.remove_escrow(session_id);

        let prefix = self.app.prefix();
        let fee_str = self.ledger.format_money(fee_paid);
        for (p, partner_name, mailed) in [(&player_a, &b_name, a_mailed), (&player_b, &a_name, b_mailed)] {
            let loc = self.app.player_langs.resolve_for_player(p);
            let msg = if fee_paid.is_positive() {
                self.app.i18n.tr(
                    &loc,
                    "trade.completed_tax",
                    &[("player", partner_name), ("tax", &fee_str)],
                )
            } else {
                self.app
                    .i18n
                    .tr(&loc, "trade.completed", &[("player", partner_name)])
            };
            prefix.send(p, &msg);
            if mailed {
                let m = self.app.i18n.tr(&loc, "trade.overflow_mailbox", &[]);
                prefix.send(p, &m);
            }
        }
    }

    async fn revert_finalizing_and_cancel(&self, server: &Server, session_id: u64, reason_key: &str) {
        {
            let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(sess) = map.get_mut(&session_id) {
                sess.phase = TradePhase::Editing;
            }
        }
        self.cancel_session(server, session_id, reason_key).await;
    }

    /// Безопасно возвращает предметы всех незавершённых трейдов в `Mailbox` при остановке сервера.
    pub fn shutdown_all(&self) {
        let drained: Vec<TradeSession> = {
            let mut map = self.sessions.lock().unwrap_or_else(PoisonError::into_inner);
            map.drain().map(|(_, s)| s).collect()
        };
        {
            let mut idx = self
                .player_session
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            idx.clear();
        }
        for sess in drained {
            if matches!(sess.phase, TradePhase::Finished) {
                continue;
            }
            for snap in sess.a.collect_items() {
                let _ = self.mailbox.deliver_item(
                    sess.a.uuid,
                    snap,
                    MailSource::TradeReturn,
                    format!("shutdown return trade #{}", sess.id),
                );
            }
            for snap in sess.b.collect_items() {
                let _ = self.mailbox.deliver_item(
                    sess.b.uuid,
                    snap,
                    MailSource::TradeReturn,
                    format!("shutdown return trade #{}", sess.id),
                );
            }
            self.remove_escrow(sess.id);
        }
    }
}

struct TradeGuiScreen {
    service: Arc<TradeService>,
    session_id: u64,
    viewer: ExaUuid,
    locale: String,
}

impl GuiScreen for TradeGuiScreen {
    fn screen_type(&self) -> Screen {
        Screen::Generic9x6
    }

    fn policy(&self) -> ClickPolicy {
        ClickPolicy::ReadOnly
    }

    fn allow_drag(&self) -> bool {
        false
    }

    fn tick_interval(&self) -> Option<u64> {
        Some(20)
    }

    fn click_cooldown(&self) -> Option<Duration> {
        Some(Duration::from_millis(120))
    }

    fn title(&self, _ctx: &GuiContext<'_>) -> TextComponent {
        let partner = {
            let map = self
                .service
                .sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            map.get(&self.session_id)
                .map(|s| {
                    if s.a.uuid == self.viewer {
                        s.b.name.clone()
                    } else {
                        s.a.name.clone()
                    }
                })
                .unwrap_or_else(|| "?".to_owned())
        };
        legacy(
            &self
                .service
                .app
                .i18n
                .tr(&self.locale, "trade.gui.title", &[("player", &partner)]),
        )
    }

    async fn render(&self, _ctx: &GuiContext<'_>) -> Vec<(u32, GuiSlot)> {
        let snap = {
            let map = self
                .service
                .sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(sess) = map.get(&self.session_id) else {
                return Vec::new();
            };
            let (me, partner) = if sess.a.uuid == self.viewer {
                (&sess.a, &sess.b)
            } else {
                (&sess.b, &sess.a)
            };
            (
                me.items.clone(),
                me.money,
                me.ready,
                partner.name.clone(),
                partner.items.clone(),
                partner.money,
                partner.ready,
                partner.awaiting_prompt,
                sess.phase,
            )
        };

        let (
            my_items,
            my_money,
            my_ready,
            partner_name,
            partner_items,
            partner_money,
            partner_ready,
            partner_typing,
            phase,
        ) = snap;

        let i18n = &self.service.app.i18n;
        let dec = self
            .service
            .app
            .config
            .read(|c| c.ledger.currency.clamped_decimals());
        let step_unit = 10_i64.saturating_pow(u32::from(dec));
        let normal_step_str = self
            .service
            .ledger
            .format_money(Money::from_minor(STEP_NORMAL.saturating_mul(step_unit)));
        let shift_step_str = self
            .service
            .ledger
            .format_money(Money::from_minor(STEP_SHIFT.saturating_mul(step_unit)));

        let mut canvas = GuiCanvas::new(6);

        // Разделитель
        let div_pane = GuiItemSpec::new("minecraft:gray_stained_glass_pane", 1).name(" ");
        for &slot in &DIVIDER_SLOTS {
            canvas.set_spec(slot, div_pane.clone());
        }
        for slot in [42u32, 43, 44, 46, 47, 51, 52, 53] {
            canvas.set_spec(slot, div_pane.clone());
        }

        // Мои предметы (левая панель)
        for (idx, &gui_slot) in MY_OFFER_SLOTS.iter().enumerate() {
            if let Some(Some(item_snap)) = my_items.get(idx)
                && let Some(stack) = item_snap.to_stack()
            {
                canvas.set_raw(gui_slot, stack);
            }
        }

        // Предметы партнёра (правая панель)
        for (idx, &gui_slot) in PARTNER_OFFER_SLOTS.iter().enumerate() {
            if let Some(Some(item_snap)) = partner_items.get(idx)
                && let Some(stack) = item_snap.to_stack()
            {
                canvas.set_raw(gui_slot, stack);
            }
        }

        // Денежные кнопки игрока
        let my_money_str = self.service.ledger.format_money(my_money);
        let partner_money_str = self.service.ledger.format_money(partner_money);

        canvas.set_spec(
            SLOT_MONEY_SUB,
            GuiItemSpec::new("minecraft:red_dye", 1)
                .name(i18n.tr(
                    &self.locale,
                    "trade.gui.money_sub",
                    &[("amount", &normal_step_str)],
                ))
                .add_lore(i18n.tr(
                    &self.locale,
                    "trade.gui.money_shift_sub",
                    &[("amount", &shift_step_str)],
                )),
        );
        canvas.set_spec(
            SLOT_MY_MONEY,
            GuiItemSpec::new("minecraft:gold_ingot", 1)
                .name(i18n.tr(
                    &self.locale,
                    "trade.gui.my_money",
                    &[("amount", &my_money_str)],
                ))
                .glint(my_money.is_positive()),
        );
        canvas.set_spec(
            SLOT_MONEY_ADD,
            GuiItemSpec::new("minecraft:lime_dye", 1)
                .name(i18n.tr(
                    &self.locale,
                    "trade.gui.money_add",
                    &[("amount", &normal_step_str)],
                ))
                .add_lore(i18n.tr(
                    &self.locale,
                    "trade.gui.money_shift_add",
                    &[("amount", &shift_step_str)],
                )),
        );
        canvas.set_spec(
            SLOT_MONEY_CUSTOM,
            GuiItemSpec::new("minecraft:name_tag", 1)
                .name(i18n.tr(&self.locale, "trade.gui.money_custom", &[]))
                .add_lore(i18n.tr(&self.locale, "trade.gui.money_custom_lore", &[])),
        );

        let mut partner_money_spec = GuiItemSpec::new("minecraft:gold_ingot", 1)
            .name(i18n.tr(
                &self.locale,
                "trade.gui.partner_money",
                &[("player", &partner_name), ("amount", &partner_money_str)],
            ))
            .glint(partner_money.is_positive());
        if partner_typing {
            partner_money_spec = partner_money_spec
                .add_lore(i18n.tr(&self.locale, "trade.gui.partner_typing", &[]));
        }
        canvas.set_spec(SLOT_PARTNER_MONEY, partner_money_spec);

        // Кнопка отмены
        canvas.set_spec(
            SLOT_CANCEL,
            GuiItemSpec::new("minecraft:barrier", 1)
                .name(i18n.tr(&self.locale, "trade.gui.cancel", &[])),
        );

        // Кнопка готовности игрока
        let my_ready_spec = match phase {
            TradePhase::Countdown { remaining_secs } => {
                let sec_s = remaining_secs.to_string();
                GuiItemSpec::new("minecraft:yellow_concrete", remaining_secs.clamp(1, 64) as u8)
                    .name(i18n.tr(
                        &self.locale,
                        "trade.gui.countdown",
                        &[("seconds", &sec_s)],
                    ))
                    .add_lore(i18n.tr(&self.locale, "trade.gui.click_unready", &[]))
                    .glint(true)
            }
            _ if my_ready => GuiItemSpec::new("minecraft:lime_concrete", 1)
                .name(i18n.tr(&self.locale, "trade.gui.ready_on", &[]))
                .add_lore(i18n.tr(&self.locale, "trade.gui.click_unready", &[]))
                .glint(true),
            _ => GuiItemSpec::new("minecraft:gray_concrete", 1)
                .name(i18n.tr(&self.locale, "trade.gui.ready_off", &[]))
                .add_lore(i18n.tr(&self.locale, "trade.gui.click_ready", &[])),
        };
        canvas.set_spec(SLOT_MY_READY, my_ready_spec);

        // Центральный индикатор отсчёта
        if let TradePhase::Countdown { remaining_secs } = phase {
            let sec_s = remaining_secs.to_string();
            canvas.set_spec(
                49,
                GuiItemSpec::new("minecraft:clock", remaining_secs.clamp(1, 64) as u8)
                    .name(i18n.tr(
                        &self.locale,
                        "trade.gui.countdown",
                        &[("seconds", &sec_s)],
                    ))
                    .glint(true),
            );
        }

        // Индикатор готовности партнёра
        let partner_ready_spec = if partner_ready {
            GuiItemSpec::new("minecraft:lime_concrete", 1)
                .name(i18n.tr(
                    &self.locale,
                    "trade.gui.partner_ready_on",
                    &[("player", &partner_name)],
                ))
                .glint(true)
        } else {
            GuiItemSpec::new("minecraft:red_concrete", 1).name(i18n.tr(
                &self.locale,
                "trade.gui.partner_ready_off",
                &[("player", &partner_name)],
            ))
        };
        canvas.set_spec(SLOT_PARTNER_READY, partner_ready_spec);

        canvas.build()
    }

    async fn on_tick(&self, ctx: &GuiContext<'_>) -> Option<Vec<(u32, GuiSlot)>> {
        enum TickAction {
            None,
            Refresh(ExaUuid, ExaUuid),
            Finalize,
        }

        let action = {
            let mut map = self
                .service
                .sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let sess = map.get_mut(&self.session_id)?;
            // Только сторона A двигает таймер, чтобы отсчёт шёл ровно 1 раз в секунду.
            if sess.a.uuid != self.viewer {
                return None;
            }
            match sess.phase {
                TradePhase::Countdown { remaining_secs } => {
                    if sess.last_countdown_tick.elapsed() < Duration::from_millis(900) {
                        TickAction::None
                    } else {
                        sess.last_countdown_tick = Instant::now();
                        if remaining_secs <= 1 {
                            sess.phase = TradePhase::Countdown { remaining_secs: 0 };
                            TickAction::Finalize
                        } else {
                            sess.phase = TradePhase::Countdown {
                                remaining_secs: remaining_secs - 1,
                            };
                            TickAction::Refresh(sess.a.uuid, sess.b.uuid)
                        }
                    }
                }
                _ => TickAction::None,
            }
        };

        match action {
            TickAction::None => {}
            TickAction::Refresh(a, b) => {
                self.service.refresh_both(ctx.server, a, b).await;
            }
            TickAction::Finalize => {
                self.service.finalize_session(ctx.server, self.session_id).await;
            }
        }
        None
    }

    async fn on_click(&self, ctx: &GuiClickContext<'_>) -> ClickOutcome {
        let prefix = self.service.app.prefix();

        // 1. Клик по нижнему инвентарю игрока -> положить предмет в свой слот трейда
        if ctx.is_player_inventory() {
            let Some(inv_slot) = ctx.player_inventory_slot() else {
                return ClickOutcome::Cancel;
            };

            // Проверяем, есть ли свободный слот и активна ли фаза редактирования/отсчёта
            let free_idx = {
                let map = self
                    .service
                    .sessions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let Some(sess) = map.get(&self.session_id) else {
                    return ClickOutcome::Close;
                };
                if matches!(sess.phase, TradePhase::Finalizing | TradePhase::Finished) {
                    return ClickOutcome::Cancel;
                }
                let side = if sess.a.uuid == self.viewer {
                    &sess.a
                } else {
                    &sess.b
                };
                side.first_free_slot()
            };

            let Some(free_idx) = free_idx else {
                let msg = self.service.app.i18n.tr(&self.locale, "trade.err.offer_full", &[]);
                prefix.send(ctx.player, &msg);
                return ClickOutcome::Cancel;
            };

            let pinv = ctx.player.get_inventory();
            let inv = pinv.as_inventory();
            // Атомарно забираем слот ДО `ItemSnapshot::from_stack().await`, исключая дюп выбросом/подменой.
            let Some(removed_stack) = inv.remove_item(inv_slot).await else {
                return ClickOutcome::Cancel;
            };
            let Ok(Some(full_snap)) = ItemSnapshot::from_stack(&removed_stack).await else {
                inv.set_item(inv_slot, Some(removed_stack)).await;
                pinv.sync();
                return ClickOutcome::Cancel;
            };
            let count = full_snap.count();
            if count == 0 {
                inv.set_item(inv_slot, Some(removed_stack)).await;
                pinv.sync();
                return ClickOutcome::Cancel;
            }

            // ПКМ переносит 1 предмет (если > 1), ЛКМ/Shift переносит весь стак.
            let take_one = matches!(ctx.click_type, ClickType::Right) && count > 1;

            let moved_snap = if take_one {
                let remain_snap = full_snap.with_count((count - 1).min(u32::from(u8::MAX)) as u8);
                let Some(remain_stack) = remain_snap.to_stack() else {
                    inv.set_item(inv_slot, Some(removed_stack)).await;
                    pinv.sync();
                    return ClickOutcome::Cancel;
                };
                inv.set_item(inv_slot, Some(remain_stack)).await;
                full_snap.with_count(1)
            } else {
                full_snap
            };
            pinv.sync();

            enum PutResult {
                Placed(ExaUuid, Vec<ItemSnapshot>, ExaUuid, Vec<ItemSnapshot>),
                ReturnAndClose(ItemSnapshot),
                ReturnAndCancel(ItemSnapshot, &'static str),
            }

            let put_result = {
                let mut map = self
                    .service
                    .sessions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                if let Some(sess) = map.get_mut(&self.session_id) {
                    if matches!(sess.phase, TradePhase::Finalizing | TradePhase::Finished) {
                        PutResult::ReturnAndCancel(moved_snap, "trade race")
                    } else if let Some(side) = sess.side_mut(self.viewer) {
                        let placed = if side.items[free_idx].is_some() {
                            if let Some(alt) = side.first_free_slot() {
                                side.items[alt] = Some(moved_snap);
                                None
                            } else {
                                Some(moved_snap)
                            }
                        } else {
                            side.items[free_idx] = Some(moved_snap);
                            None
                        };
                        if let Some(unplaced) = placed {
                            PutResult::ReturnAndCancel(unplaced, "trade slot full")
                        } else {
                            sess.reset_ready();
                            PutResult::Placed(
                                sess.a.uuid,
                                sess.a.collect_items(),
                                sess.b.uuid,
                                sess.b.collect_items(),
                            )
                        }
                    } else {
                        PutResult::ReturnAndCancel(moved_snap, "trade side missing")
                    }
                } else {
                    // Сессия исчезла во время await — возвращаем предмет уже после освобождения мьютекса!
                    PutResult::ReturnAndClose(moved_snap)
                }
            };

            let escrow_snap = match put_result {
                PutResult::Placed(a_uuid, a_items, b_uuid, b_items) => {
                    (a_uuid, a_items, b_uuid, b_items)
                }
                PutResult::ReturnAndClose(snap) => {
                    let _ = self
                        .service
                        .mailbox
                        .give_or_mail(ctx.player, &snap, MailSource::TradeReturn, "trade race")
                        .await;
                    return ClickOutcome::Close;
                }
                PutResult::ReturnAndCancel(snap, reason) => {
                    let _ = self
                        .service
                        .mailbox
                        .give_or_mail(ctx.player, &snap, MailSource::TradeReturn, reason)
                        .await;
                    return ClickOutcome::Cancel;
                }
            };

            self.service.sync_escrow_for(
                self.session_id,
                escrow_snap.0,
                escrow_snap.1,
                escrow_snap.2,
                escrow_snap.3,
                false,
            );
            self.service
                .refresh_both(ctx.server, escrow_snap.0, escrow_snap.2)
                .await;
            return ClickOutcome::Cancel;
        }

        if !ctx.is_top_inventory() {
            return ClickOutcome::Cancel;
        }
        let slot = ctx.raw_slot as u32;

        // 2. Клик по своему слоту в левой панели -> забрать предмет обратно в инвентарь
        if let Some(offer_idx) = MY_OFFER_SLOTS.iter().position(|&s| s == slot) {
            let extracted = {
                let mut map = self
                    .service
                    .sessions
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let Some(sess) = map.get_mut(&self.session_id) else {
                    return ClickOutcome::Close;
                };
                if matches!(sess.phase, TradePhase::Finalizing | TradePhase::Finished) {
                    return ClickOutcome::Cancel;
                }
                let item = sess
                    .side_mut(self.viewer)
                    .and_then(|side| side.items[offer_idx].take());
                if let Some(snap) = item {
                    sess.reset_ready();
                    Some((
                        snap,
                        sess.a.uuid,
                        sess.a.collect_items(),
                        sess.b.uuid,
                        sess.b.collect_items(),
                    ))
                } else {
                    None
                }
            };

            if let Some((snap, a_u, a_i, b_u, b_i)) = extracted {
                self.service
                    .sync_escrow_for(self.session_id, a_u, a_i, b_u, b_i, false);
                let _ = self
                    .service
                    .mailbox
                    .give_or_mail(
                        ctx.player,
                        &snap,
                        MailSource::TradeReturn,
                        format!("trade #{} take back", self.session_id),
                    )
                    .await;
                self.service.refresh_both(ctx.server, a_u, b_u).await;
            }
            return ClickOutcome::Cancel;
        }

        // 3. Управляющие кнопки
        match slot {
            SLOT_CANCEL => {
                self.service
                    .cancel_session(ctx.server, self.session_id, "trade.cancelled.manual")
                    .await;
                ClickOutcome::Cancel
            }
            SLOT_MONEY_SUB | SLOT_MONEY_ADD => {
                let dec = self
                    .service
                    .app
                    .config
                    .read(|c| c.ledger.currency.clamped_decimals());
                let unit = 10_i64.saturating_pow(u32::from(dec));
                let delta_units = if ctx.is_shift() { STEP_SHIFT } else { STEP_NORMAL };
                let delta = Money::from_minor(delta_units.saturating_mul(unit));

                let current = {
                    let map = self
                        .service
                        .sessions
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let Some(sess) = map.get(&self.session_id) else {
                        return ClickOutcome::Close;
                    };
                    if matches!(sess.phase, TradePhase::Finalizing | TradePhase::Finished) {
                        return ClickOutcome::Cancel;
                    }
                    if sess.a.uuid == self.viewer {
                        sess.a.money
                    } else {
                        sess.b.money
                    }
                };

                let target = if slot == SLOT_MONEY_ADD {
                    let bal = match self.service.ledger.balance(self.viewer).await {
                        Ok(b) => b,
                        Err(err) => {
                            let err_s = err.to_string();
                            let msg = self.service.app.i18n.tr(
                                &self.locale,
                                "error.ledger",
                                &[("reason", &err_s)],
                            );
                            prefix.send(ctx.player, &msg);
                            return ClickOutcome::Cancel;
                        }
                    };
                    current.saturating_add(delta).min(bal)
                } else {
                    current.saturating_sub(delta).max(Money::ZERO)
                };

                let pair = {
                    let mut map = self
                        .service
                        .sessions
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let Some(sess) = map.get_mut(&self.session_id) else {
                        return ClickOutcome::Close;
                    };
                    if matches!(sess.phase, TradePhase::Finalizing | TradePhase::Finished) {
                        return ClickOutcome::Cancel;
                    }
                    if let Some(side) = sess.side_mut(self.viewer) {
                        if side.money == target {
                            return ClickOutcome::Cancel;
                        }
                        side.money = target;
                    }
                    sess.reset_ready();
                    (sess.a.uuid, sess.b.uuid)
                };
                self.service.refresh_both(ctx.server, pair.0, pair.1).await;
                ClickOutcome::Cancel
            }
            SLOT_MONEY_CUSTOM => {
                let partner = {
                    let mut map = self
                        .service
                        .sessions
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let Some(sess) = map.get_mut(&self.session_id) else {
                        return ClickOutcome::Close;
                    };
                    if matches!(sess.phase, TradePhase::Finalizing | TradePhase::Finished) {
                        return ClickOutcome::Cancel;
                    }
                    if let Some(side) = sess.side_mut(self.viewer) {
                        side.awaiting_prompt = true;
                    }
                    sess.reset_ready();
                    sess.partner_uuid(self.viewer)
                };

                if let (Some(gui), Some(partner_uuid)) = (self.service.app.gui(), partner) {
                    gui.refresh(ctx.server, partner_uuid).await;
                    let timeout = self
                        .service
                        .app
                        .config
                        .read(|c| c.trade.prompt_timeout_secs.max(10));
                    let prompt_text = self.service.app.i18n.tr(
                        &self.locale,
                        "trade.prompt.money",
                        &[("seconds", &timeout.to_string())],
                    );

                    let svc_in = Arc::clone(&self.service);
                    let sid_in = self.session_id;
                    let viewer_in = self.viewer;
                    let loc_in = self.locale.clone();

                    let svc_cancel = Arc::clone(&self.service);
                    let sid_cancel = self.session_id;
                    let viewer_cancel = self.viewer;
                    let loc_cancel = self.locale.clone();

                    let req = PromptRequest::new(
                        ctx.player,
                        format!("{}{prompt_text}", prefix.raw()),
                        timeout,
                        move |pctx| {
                            let svc = Arc::clone(&svc_in);
                            let loc = loc_in.clone();
                            async move {
                                let Some(player) = pctx.player() else {
                                    svc.cancel_session(&pctx.server, sid_in, "trade.cancelled.disconnect")
                                        .await;
                                    return;
                                };
                                let pfx = svc.app.prefix();
                                match svc.ledger.parse_money(&pctx.message) {
                                    Some(amt) if amt.is_non_negative() => {
                                        let ok_bal = svc
                                            .ledger
                                            .balance(viewer_in)
                                            .await
                                            .map(|b| b >= amt)
                                            .unwrap_or(false);
                                        if !ok_bal {
                                            let m = svc.app.i18n.tr(
                                                &loc,
                                                "error.insufficient_funds",
                                                &[("amount", &svc.ledger.format_money(amt))],
                                            );
                                            pfx.send(&player, &m);
                                        } else {
                                            let mut map = svc
                                                .sessions
                                                .lock()
                                                .unwrap_or_else(PoisonError::into_inner);
                                            if let Some(sess) = map.get_mut(&sid_in) {
                                                if let Some(side) = sess.side_mut(viewer_in) {
                                                    side.money = amt;
                                                    side.awaiting_prompt = false;
                                                }
                                                sess.reset_ready();
                                            }
                                        }
                                    }
                                    _ => {
                                        let m = svc.app.i18n.tr(&loc, "error.invalid_amount", &[]);
                                        pfx.send(&player, &m);
                                    }
                                }
                                reopen_after_prompt(&svc, &pctx.server, sid_in, viewer_in, loc)
                                    .await;
                            }
                        },
                    )
                    .on_cancel(move |cctx| {
                        let svc = Arc::clone(&svc_cancel);
                        let loc = loc_cancel.clone();
                        async move {
                            if cctx.reason == PromptCancelReason::PlayerLeft {
                                if let Some(srv) = cctx.server {
                                    svc.cancel_session(
                                        &srv,
                                        sid_cancel,
                                        "trade.cancelled.disconnect",
                                    )
                                    .await;
                                }
                                return;
                            }
                            if let Some(srv) = cctx.server {
                                reopen_after_prompt(&svc, &srv, sid_cancel, viewer_cancel, loc)
                                    .await;
                            }
                        }
                    });

                    gui.prompts().ask(req).await;
                }
                ClickOutcome::Cancel
            }
            SLOT_MY_READY => {
                // Проверяем баланс перед включением готовности
                let (want_ready, my_money, partner_uuid, partner_money) = {
                    let map = self
                        .service
                        .sessions
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let Some(sess) = map.get(&self.session_id) else {
                        return ClickOutcome::Close;
                    };
                    if matches!(sess.phase, TradePhase::Finalizing | TradePhase::Finished) {
                        return ClickOutcome::Cancel;
                    }
                    let (me, other) = if sess.a.uuid == self.viewer {
                        (&sess.a, &sess.b)
                    } else {
                        (&sess.b, &sess.a)
                    };
                    (!me.ready, me.money, other.uuid, other.money)
                };

                if want_ready && my_money.is_positive() {
                    let has = self
                        .service
                        .ledger
                        .has(self.viewer, my_money)
                        .await
                        .unwrap_or(false);
                    if !has {
                        let amt_s = self.service.ledger.format_money(my_money);
                        let msg = self.service.app.i18n.tr(
                            &self.locale,
                            "error.insufficient_funds",
                            &[("amount", &amt_s)],
                        );
                        prefix.send(ctx.player, &msg);
                        return ClickOutcome::Cancel;
                    }
                }

                // Также проверяем баланс партнёра, если оба становятся готовы
                let mut start_now_instant = false;
                let pair = {
                    let mut map = self
                        .service
                        .sessions
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    let Some(sess) = map.get_mut(&self.session_id) else {
                        return ClickOutcome::Close;
                    };
                    if matches!(sess.phase, TradePhase::Finalizing | TradePhase::Finished) {
                        return ClickOutcome::Cancel;
                    }
                    if let Some(side) = sess.side_mut(self.viewer) {
                        side.ready = want_ready;
                    }
                    if sess.a.ready && sess.b.ready {
                        // Нельзя подтвердить полностью пустой трейд (0 предметов и 0 денег у обоих)
                        let nothing = sess.a.item_count() == 0
                            && sess.b.item_count() == 0
                            && sess.a.money.is_zero()
                            && sess.b.money.is_zero();
                        if nothing {
                            sess.a.ready = false;
                            sess.b.ready = false;
                            let msg = self
                                .service
                                .app
                                .i18n
                                .tr(&self.locale, "trade.err.empty_trade", &[]);
                            prefix.send(ctx.player, &msg);
                        } else {
                            let cd = self.service.app.config.read(|c| c.trade.countdown_secs);
                            sess.phase = TradePhase::Countdown { remaining_secs: cd };
                            sess.last_countdown_tick = Instant::now();
                            if cd == 0 {
                                start_now_instant = true;
                            }
                        }
                    } else if matches!(sess.phase, TradePhase::Countdown { .. }) {
                        sess.phase = TradePhase::Editing;
                    }
                    (sess.a.uuid, sess.b.uuid)
                };

                let _ = (partner_uuid, partner_money);
                if start_now_instant {
                    self.service
                        .finalize_session(ctx.server, self.session_id)
                        .await;
                } else {
                    self.service.refresh_both(ctx.server, pair.0, pair.1).await;
                }
                ClickOutcome::Cancel
            }
            _ => ClickOutcome::Cancel,
        }
    }

    async fn on_close(&self, ctx: &GuiCloseContext<'_>) {
        // Если игрок закрыл окно для ввода суммы в чат — не отменяем трейд!
        let should_cancel = {
            let map = self
                .service
                .sessions
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(sess) = map.get(&self.session_id) else {
                return;
            };
            if matches!(sess.phase, TradePhase::Finalizing | TradePhase::Finished) {
                return;
            }
            let awaiting = if sess.a.uuid == self.viewer {
                sess.a.awaiting_prompt
            } else {
                sess.b.awaiting_prompt
            };
            !awaiting || ctx.reason == GuiCloseReason::PlayerDisconnected
        };

        if should_cancel {
            let key = match ctx.reason {
                GuiCloseReason::PlayerDisconnected => "trade.cancelled.disconnect",
                _ => "trade.cancelled.closed",
            };
            self.service
                .cancel_session(ctx.server, self.session_id, key)
                .await;
        }
    }
}

async fn reopen_after_prompt(
    service: &Arc<TradeService>,
    server: &Server,
    session_id: u64,
    viewer: ExaUuid,
    locale: String,
) {
    let partner = {
        let mut map = service
            .sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(sess) = map.get_mut(&session_id) else {
            return;
        };
        if let Some(side) = sess.side_mut(viewer) {
            side.awaiting_prompt = false;
        }
        sess.partner_uuid(viewer)
    };

    let Some(player) = server.get_player_by_uuid(viewer.to_wit()) else {
        service
            .cancel_session(server, session_id, "trade.cancelled.disconnect")
            .await;
        return;
    };

    if let Some(gui) = service.app.gui() {
        gui.open(
            server,
            &player,
            TradeGuiScreen {
                service: Arc::clone(service),
                session_id,
                viewer,
                locale,
            },
        )
        .await;
        if let Some(p) = partner {
            gui.refresh(server, p).await;
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trade_reset_ready_cancels_countdown() {
        let a = ExaUuid::from_u128(1);
        let b = ExaUuid::from_u128(2);
        let mut sess = TradeSession {
            id: 42,
            a: TradeSide::new(a, "Alice".into()),
            b: TradeSide::new(b, "Bob".into()),
            phase: TradePhase::Countdown { remaining_secs: 2 },
            last_countdown_tick: Instant::now(),
        };
        sess.a.ready = true;
        sess.b.ready = true;

        sess.reset_ready();
        assert!(!sess.a.ready);
        assert!(!sess.b.ready);
        assert_eq!(sess.phase, TradePhase::Editing);
    }

    fn sample_diamond_snap() -> ItemSnapshot {
        ItemSnapshot {
            nbt: SerializableNbtTree {
                root: 0,
                tags: vec![
                    SerializableNbtTag::Compound(vec![
                        SerializableNbtEntry {
                            key: "id".to_owned(),
                            value: 1,
                        },
                        SerializableNbtEntry {
                            key: "count".to_owned(),
                            value: 2,
                        },
                    ]),
                    SerializableNbtTag::StringTag("minecraft:diamond".to_owned()),
                    SerializableNbtTag::Int(1),
                ],
            },
        }
    }

    #[test]
    fn trade_side_slots_capacity_is_16() {
        let mut side = TradeSide::new(ExaUuid::from_u128(1), "Alice".into());
        assert_eq!(side.first_free_slot(), Some(0));
        for idx in 0..16 {
            side.items[idx] = Some(sample_diamond_snap());
        }
        assert_eq!(side.first_free_slot(), None);
        assert_eq!(side.item_count(), 16);
    }
}
