use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use exa_core::prelude::*;
use pumpkin_plugin_api::boss_bar::{BossBarColor, BossBarDivision};
use pumpkin_plugin_api::common::ClickType;
use pumpkin_plugin_api::player::Player;
use pumpkin_plugin_api::{ItemStack, ItemStackExt, Screen, Server, TextComponent, scheduler};
use serde::{Deserialize, Serialize};

use crate::config::EconomyConfig;
use crate::item_util::{normalize_item_key, short_item_key, take_vanilla_items};
use crate::ledger::{EconomyLedger, LedgerError};
use crate::mailbox::{MailSource, MailboxService};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShopCategory {
    pub id: String,
    pub title: String,
    pub icon: String,
    #[serde(default)]
    pub slot: Option<u32>,
    /// Опциональная валюта категории (`None` = основная валюта).
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub items: Vec<ShopItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShopItem {
    pub item_key: String,
    #[serde(default)]
    pub buy_price: Option<String>,
    #[serde(default)]
    pub sell_price: Option<String>,
    #[serde(default = "default_min_mult")]
    pub min_price_multiplier: f64,
    #[serde(default = "default_max_mult")]
    pub max_price_multiplier: f64,
    #[serde(default = "default_elasticity")]
    pub elasticity: f64,
    #[serde(default)]
    pub daily_sell_limit: u32,
    #[serde(default)]
    pub slot: Option<u32>,
    /// Опциональная валюта товара (переопределяет валюту категории).
    #[serde(default)]
    pub currency: Option<String>,
}

const fn default_min_mult() -> f64 {
    0.5
}

const fn default_max_mult() -> f64 {
    2.0
}

const fn default_elasticity() -> f64 {
    0.0015
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ResolvedShopItem {
    pub category_id: String,
    pub item_key: String,
    pub base_buy: Option<Money>,
    pub base_sell: Option<Money>,
    pub min_mult: f64,
    pub max_mult: f64,
    pub elasticity: f64,
    pub daily_sell_limit: u32,
    pub slot: Option<u32>,
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ShopRuntimeState {
    utc_day: u32,
    price_factors: HashMap<String, f64>,
    /// `(player_uuid, normalized_item_key) -> sold_today`
    daily_sold: HashMap<(ExaUuid, String), u32>,
}

#[derive(Debug, Clone)]
struct ShopCatalog {
    categories: Vec<ShopCategory>,
    by_category: HashMap<String, Vec<ResolvedShopItem>>,
    by_item: HashMap<String, ResolvedShopItem>,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum BuyOutcome {
    Bought {
        item_key: String,
        qty: u32,
        total_cost: Money,
        currency: Option<String>,
        mailed_overflow: bool,
    },
    NotBuyable,
    InvalidQty,
    InsufficientFunds {
        have: Money,
        need: Money,
        currency: Option<String>,
    },
    Error(String),
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SellSummary {
    pub total_items: u32,
    pub total_payout: Money,
    pub currency: Option<String>,
    pub skipped_quota: u32,
    pub skipped_unsellable: u32,
    pub multiplier: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SellEscrowStore {
    entries: HashMap<ExaUuid, Vec<ItemSnapshot>>,
}

const SELL_BOOST_BAR_ID: &str = "exa_eco_sell_boost";

#[derive(Debug, Clone, Copy)]
pub struct GlobalSellBoost {
    pub multiplier: f64,
    pub started_at: u64,
    pub ends_at: u64,
}

pub struct ShopService {
    fs: Arc<PluginFs>,
    config: Arc<JsonConfig<EconomyConfig>>,
    ledger: Arc<EconomyLedger>,
    mailbox: Arc<MailboxService>,
    bossbar: Arc<BossBarManager>,
    i18n: Arc<I18n>,
    player_langs: Arc<PlayerLocaleStore>,
    perms: PermRegistry,
    catalog: RwLock<ShopCatalog>,
    runtime: Arc<DirtyStore<ShopRuntimeState>>,
    sell_escrow: Arc<DirtyStore<SellEscrowStore>>,
    active_boost: RwLock<Option<GlobalSellBoost>>,
}

impl ShopService {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        fs: Arc<PluginFs>,
        config: Arc<JsonConfig<EconomyConfig>>,
        ledger: Arc<EconomyLedger>,
        mailbox: Arc<MailboxService>,
        bossbar: Arc<BossBarManager>,
        i18n: Arc<I18n>,
        player_langs: Arc<PlayerLocaleStore>,
        perms: PermRegistry,
    ) -> Arc<Self> {
        let runtime = DirtyStore::<ShopRuntimeState>::load(
            Arc::clone(&fs),
            "shop_state.bin",
            StorageFormat::Binary,
        );
        let sell_escrow = DirtyStore::<SellEscrowStore>::load(
            Arc::clone(&fs),
            "shop_sell_escrow.bin",
            StorageFormat::Binary,
        );

        // Crash recovery: возвращаем предметы, оставшиеся в открытом `/sell gui` при падении сервера.
        let orphaned = sell_escrow.mutate(|st| std::mem::take(&mut st.entries));
        if !orphaned.is_empty() {
            let mut restored = 0usize;
            for (uuid, items) in orphaned {
                for snap in items {
                    let _ = mailbox.deliver_item(
                        uuid,
                        snap,
                        MailSource::ShopOverflow,
                        "crash recovery sell chest",
                    );
                    restored += 1;
                }
            }
            let _ = sell_escrow.flush();
            tracing::warn!(
                plugin = "ExaEconomy",
                restored_items = restored,
                "recovered orphaned sell chest items into player mailboxes"
            );
        }

        let svc = Arc::new(Self {
            fs,
            config,
            ledger,
            mailbox,
            bossbar,
            i18n,
            player_langs,
            perms,
            catalog: RwLock::new(ShopCatalog {
                categories: Vec::new(),
                by_category: HashMap::new(),
                by_item: HashMap::new(),
            }),
            runtime,
            sell_escrow,
            active_boost: RwLock::new(None),
        });
        svc.reload_catalog();
        svc
    }

    fn sync_sell_escrow(&self, uuid: ExaUuid, items: Vec<ItemSnapshot>) {
        let changed = self.sell_escrow.mutate_if(|st| {
            if items.is_empty() {
                let removed = st.entries.remove(&uuid).is_some();
                (removed, removed)
            } else {
                let same = st.entries.get(&uuid).is_some_and(|prev| {
                    prev.len() == items.len()
                        && prev.iter().zip(items.iter()).all(|(a, b)| a.nbt == b.nbt)
                });
                if same {
                    (false, false)
                } else {
                    st.entries.insert(uuid, items);
                    (true, true)
                }
            }
        });
        if changed {
            let _ = self.sell_escrow.flush();
        }
    }

    fn clear_sell_escrow(&self, uuid: ExaUuid) {
        let removed = self.sell_escrow.mutate_if(|st| {
            let was = st.entries.remove(&uuid).is_some();
            (was, was)
        });
        if removed {
            let _ = self.sell_escrow.flush();
        }
    }

    pub fn register_tasks(self: &Arc<Self>, app: &ExaApp<EconomyConfig>) {
        app.track_dirty(&self.runtime, Some(20 * 30));
        app.track_dirty(&self.sell_escrow, None);

        let interval_secs = self
            .config
            .read(|c| c.shop.price_decay_interval_secs.max(30));
        let period_ticks = interval_secs.saturating_mul(20);
        let weak = Arc::downgrade(self);
        app.track_autosave(AutoSaveHandle::from_task_id(
            scheduler::schedule_repeating_task(period_ticks, period_ticks, move |_server| {
                let weak = weak.clone();
                async move {
                    if let Some(svc) = weak.upgrade() {
                        svc.decay_dynamic_prices();
                    }
                }
            }),
        ));

        // Тик глобального sell-буста и прогресса BossBar (раз в 2 секунды; no-op когда буста нет).
        let weak_boost = Arc::downgrade(self);
        app.track_autosave(AutoSaveHandle::from_task_id(
            scheduler::schedule_repeating_task(40, 40, move |server| {
                let weak = weak_boost.clone();
                async move {
                    if let Some(svc) = weak.upgrade() {
                        svc.tick_sell_boost(&server).await;
                    }
                }
            }),
        ));
    }

    /// Перечитывает `shops/*.json` (если папка пуста — генерирует 4 стартовые категории).
    pub fn reload_catalog(&self) {
        self.ensure_default_shops();
        let files = self.fs.list_files_in("shops").unwrap_or_default();
        let mut categories = Vec::new();

        for path in files {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.ends_with(".json") {
                continue;
            }
            let rel = format!("shops/{name}");
            if let Ok(SafeRead::Found(raw)) = self.fs.read_string(&rel) {
                match serde_json::from_str::<ShopCategory>(&raw) {
                    Ok(cat) if !cat.id.trim().is_empty() => categories.push(cat),
                    Ok(_) => {}
                    Err(err) => {
                        tracing::warn!(
                            plugin = "ExaEconomy",
                            file = %rel,
                            error = %err,
                            "invalid shop category JSON"
                        );
                    }
                }
            }
        }

        categories.sort_by(|a, b| a.slot.cmp(&b.slot).then_with(|| a.id.cmp(&b.id)));

        let mut by_category: HashMap<String, Vec<ResolvedShopItem>> = HashMap::new();
        let mut by_item: HashMap<String, ResolvedShopItem> = HashMap::new();

        self.config.read(|cfg| {
            for cat in &categories {
                let mut resolved_list = Vec::with_capacity(cat.items.len());
                for item in &cat.items {
                    let norm = normalize_item_key(&item.item_key);
                    if norm.is_empty() {
                        continue;
                    }
                    let requested_cur = item
                        .currency
                        .as_deref()
                        .or(cat.currency.as_deref())
                        .map(str::trim)
                        .filter(|s| !s.is_empty());
                    let (resolved_cur_id, cur_cfg) = match cfg.ledger.find_currency(requested_cur) {
                        Some((cid, ccfg, false)) => (Some(cid), ccfg),
                        Some((_, ccfg, true)) => (None, ccfg),
                        None => (None, cfg.ledger.currency.clone()),
                    };
                    let base_buy = item
                        .buy_price
                        .as_deref()
                        .and_then(|s| cur_cfg.parse_amount(s))
                        .filter(|m| m.is_positive());
                    let base_sell = item
                        .sell_price
                        .as_deref()
                        .and_then(|s| cur_cfg.parse_amount(s))
                        .filter(|m| m.is_positive());
                    let min_m = item.min_price_multiplier.clamp(0.1, 1.0);
                    let max_m = item.max_price_multiplier.clamp(1.0, 10.0);
                    let resolved = ResolvedShopItem {
                        category_id: cat.id.clone(),
                        item_key: norm.clone(),
                        base_buy,
                        base_sell,
                        min_mult: min_m,
                        max_mult: max_m,
                        elasticity: item.elasticity.clamp(0.0, 0.25),
                        daily_sell_limit: item.daily_sell_limit,
                        slot: item.slot,
                        currency: resolved_cur_id,
                    };
                    by_item.entry(norm).or_insert_with(|| resolved.clone());
                    resolved_list.push(resolved);
                }
                by_category.insert(cat.id.to_ascii_lowercase(), resolved_list);
            }
        });

        let mut guard = self.catalog.write().unwrap_or_else(PoisonError::into_inner);
        *guard = ShopCatalog {
            categories,
            by_category,
            by_item,
        };
    }

    fn ensure_default_shops(&self) {
        let existing = self.fs.list_files_in("shops").unwrap_or_default();
        if existing
            .iter()
            .any(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        {
            return;
        }
        for cat in default_categories() {
            if let Ok(json) = serde_json::to_string_pretty(&cat) {
                let rel = format!("shops/{}.json", cat.id);
                let _ = self.fs.write_string_atomic(&rel, &json);
            }
        }
    }

    #[must_use]
    pub fn categories(&self) -> Vec<ShopCategory> {
        self.catalog
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .categories
            .clone()
    }

    #[must_use]
    pub fn category_items(&self, category_id: &str) -> Vec<ResolvedShopItem> {
        self.catalog
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .by_category
            .get(&category_id.to_ascii_lowercase())
            .cloned()
            .unwrap_or_default()
    }

    #[must_use]
    pub fn find_item(&self, item_key: &str) -> Option<ResolvedShopItem> {
        let norm = normalize_item_key(item_key);
        self.catalog
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .by_item
            .get(&norm)
            .cloned()
    }

    /// Возвращает список всех нормализованных ID предметов в каталоге магазина (для автодополнения).
    #[must_use]
    pub fn all_item_keys(&self) -> Vec<String> {
        self.catalog
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .by_item
            .keys()
            .cloned()
            .collect()
    }

    /// Возвращает текущий множитель динамической цены предмета (`1.0` если динамика выключена).
    #[must_use]
    pub fn current_price_factor(&self, item_key: &str) -> f64 {
        if !self.config.read(|c| c.shop.dynamic_pricing_enabled) {
            return 1.0;
        }
        let norm = normalize_item_key(item_key);
        self.runtime
            .read(|st| st.price_factors.get(&norm).copied().unwrap_or(1.0))
    }

    /// Детерминированный список «Товаров дня» на текущий UTC-день (не требует миграции `shop_state.bin`).
    #[must_use]
    pub fn daily_deals(&self) -> Vec<ResolvedShopItem> {
        let (enabled, count) = self
            .config
            .read(|c| (c.shop.daily_deals_enabled, c.shop.daily_deals_count));
        if !enabled || count == 0 {
            return Vec::new();
        }
        let today = Self::current_utc_day();
        let mut all: Vec<ResolvedShopItem> = self
            .catalog
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .by_item
            .values()
            .cloned()
            .collect();
        if all.is_empty() {
            return Vec::new();
        }
        all.sort_by(|a, b| a.item_key.cmp(&b.item_key));
        all.sort_by_key(|item| daily_deal_hash(today, &item.item_key));
        all.truncate(count);
        all
    }

    #[must_use]
    pub fn is_daily_deal(&self, item_key: &str) -> bool {
        let norm = normalize_item_key(item_key);
        if norm.is_empty() {
            return false;
        }
        self.daily_deals().iter().any(|i| i.item_key == norm)
    }

    /// Возвращает модификаторы `(buy_mul, sell_mul)` для «Товара дня» (`(1.0, 1.0)` для обычных товаров).
    fn daily_deal_modifiers(&self, item_key: &str) -> (f64, f64) {
        if !self.is_daily_deal(item_key) {
            return (1.0, 1.0);
        }
        let (disc_pct, bonus_pct) = self.config.read(|c| {
            (
                c.shop.daily_deal_buy_discount_percent,
                c.shop.daily_deal_sell_bonus_percent,
            )
        });
        let buy_mul = (1.0 - disc_pct.clamp(0.0, 80.0) / 100.0).max(0.1);
        let sell_mul = 1.0 + bonus_pct.clamp(0.0, 200.0) / 100.0;
        (buy_mul, sell_mul)
    }

    fn buy_unit_at_factor(item: &ResolvedShopItem, factor: f64, buy_deal_mul: f64) -> Option<Money> {
        let base = item.base_buy?;
        let scaled = ((base.minor() as f64) * factor * buy_deal_mul)
            .round()
            .max(1.0) as i64;
        Some(Money::from_minor(scaled))
    }

    /// Цена продажи 1 шт. при заданном `factor`, VIP/буст-множителе и бонусе «Товара дня».
    /// Жёсткий анти-арбитражный инвариант: цена продажи (даже с VIP + буст + Товар дня)
    /// всегда строго ниже цены покупки при том же `factor` (не выше 90% цены покупки).
    fn sell_unit_at_factor(
        item: &ResolvedShopItem,
        factor: f64,
        perm_multiplier: f64,
        buy_deal_mul: f64,
        sell_deal_mul: f64,
    ) -> Option<Money> {
        let base = item.base_sell?;
        let mult = (perm_multiplier * sell_deal_mul).clamp(1.0, 20.0);
        let mut scaled = ((base.minor() as f64) * factor * mult).round().max(1.0) as i64;
        if let Some(buy_unit) = Self::buy_unit_at_factor(item, factor, buy_deal_mul) {
            let buy_minor = buy_unit.minor();
            let cap = if buy_minor > 1 {
                (((buy_minor as f64) * 0.90).floor() as i64)
                    .min(buy_minor - 1)
                    .max(1)
            } else {
                1
            };
            scaled = scaled.min(cap);
        }
        Some(Money::from_minor(scaled))
    }

    #[must_use]
    pub fn effective_buy_unit(&self, item: &ResolvedShopItem) -> Option<Money> {
        let factor = self.current_price_factor(&item.item_key);
        let (buy_deal_mul, _) = self.daily_deal_modifiers(&item.item_key);
        Self::buy_unit_at_factor(item, factor, buy_deal_mul)
    }

    #[must_use]
    pub fn effective_sell_unit(&self, item: &ResolvedShopItem, perm_multiplier: f64) -> Option<Money> {
        let factor = self.current_price_factor(&item.item_key);
        let (buy_deal_mul, sell_deal_mul) = self.daily_deal_modifiers(&item.item_key);
        Self::sell_unit_at_factor(item, factor, perm_multiplier, buy_deal_mul, sell_deal_mul)
    }

    /// Ступенчатый (интегральный) расчёт стоимости оптовой покупки по средней точке каждого шага.
    /// Возвращает `(итоговая сумма, новый factor после сделки)`.
    fn simulate_bulk_buy(&self, item: &ResolvedShopItem, qty: u32) -> Option<(Money, f64)> {
        if qty == 0 {
            return Some((Money::ZERO, self.current_price_factor(&item.item_key)));
        }
        let dynamic = self.config.read(|c| c.shop.dynamic_pricing_enabled);
        let (buy_deal_mul, _) = self.daily_deal_modifiers(&item.item_key);
        let mut factor = self.current_price_factor(&item.item_key);
        if !dynamic || item.elasticity <= 0.0 {
            let unit = Self::buy_unit_at_factor(item, factor, buy_deal_mul)?;
            return Some((unit.checked_mul(i64::from(qty))?, factor));
        }

        let mut total_minor: i64 = 0;
        let step_mul = 1.0 + item.elasticity;
        for _ in 0..qty {
            let next = (factor * step_mul).clamp(item.min_mult, item.max_mult);
            let mid = (factor + next) * 0.5;
            let unit = Self::buy_unit_at_factor(item, mid, buy_deal_mul)?;
            total_minor = total_minor.checked_add(unit.minor())?;
            factor = next;
        }
        Some((Money::from_minor(total_minor), factor))
    }

    /// Ступенчатый (интегральный) расчёт выплаты за оптовую продажу по средней точке каждого шага.
    /// Симметричен `simulate_bulk_buy`, гарантируя невозможность арбитража на любом объёме.
    fn simulate_bulk_sell(
        &self,
        item: &ResolvedShopItem,
        start_factor: f64,
        qty: u32,
        perm_multiplier: f64,
    ) -> Option<(Money, f64)> {
        if qty == 0 {
            return Some((Money::ZERO, start_factor));
        }
        let dynamic = self.config.read(|c| c.shop.dynamic_pricing_enabled);
        let (buy_deal_mul, sell_deal_mul) = self.daily_deal_modifiers(&item.item_key);
        let mut factor = start_factor;
        if !dynamic || item.elasticity <= 0.0 {
            let unit = Self::sell_unit_at_factor(
                item,
                factor,
                perm_multiplier,
                buy_deal_mul,
                sell_deal_mul,
            )?;
            return Some((unit.checked_mul(i64::from(qty))?, factor));
        }

        let mut total_minor: i64 = 0;
        let step_div = 1.0 + item.elasticity;
        for _ in 0..qty {
            let next = (factor / step_div).clamp(item.min_mult, item.max_mult);
            let mid = (factor + next) * 0.5;
            let unit = Self::sell_unit_at_factor(
                item,
                mid,
                perm_multiplier,
                buy_deal_mul,
                sell_deal_mul,
            )?;
            total_minor = total_minor.checked_add(unit.minor())?;
            factor = next;
        }
        Some((Money::from_minor(total_minor), factor))
    }

    fn apply_demand_delta(&self, item: &ResolvedShopItem, qty: u32, is_buy: bool) {
        if !self.config.read(|c| c.shop.dynamic_pricing_enabled)
            || item.elasticity <= 0.0
            || qty == 0
        {
            return;
        }
        let key = item.item_key.clone();
        let step = 1.0 + item.elasticity;
        let power = step.powi(qty.min(100_000) as i32);
        self.runtime.mutate(|st| {
            let cur = st.price_factors.get(&key).copied().unwrap_or(1.0);
            let next = if is_buy {
                let raw = cur * power;
                if raw.is_finite() {
                    raw.clamp(item.min_mult, item.max_mult)
                } else {
                    item.max_mult
                }
            } else {
                let raw = cur / power;
                if raw.is_finite() {
                    raw.clamp(item.min_mult, item.max_mult)
                } else {
                    item.min_mult
                }
            };
            st.price_factors.insert(key, next);
        });
    }

    /// Зачисляет выручку продавцу в нужной валюте, а при отказе счёта (лимит баланса/PVault/заморозка)
    /// гарантированно перенаправляет выплату в `Mailbox`, исключая потерю предметов.
    async fn pay_seller_or_mailbox(
        &self,
        uuid: ExaUuid,
        currency: Option<&str>,
        payout: Money,
        reason: String,
    ) {
        if !payout.is_positive() {
            return;
        }
        if let Err(err) = self
            .ledger
            .deposit_currency(uuid, currency, payout, reason.clone(), None, false)
            .await
        {
            tracing::warn!(
                plugin = "ExaEconomy",
                player = %uuid,
                amount = payout.minor(),
                error = %err,
                "shop sell deposit failed; routing payout safely to mailbox"
            );
            let cur = currency
                .map(str::to_owned)
                .unwrap_or_else(|| self.ledger.currency_id());
            let _ = self.mailbox.deliver_currency(
                uuid,
                payout,
                cur,
                MailSource::FailedRefund,
                reason,
            );
        }
    }

    pub fn decay_dynamic_prices(&self) {
        let (enabled, step_pct) = self
            .config
            .read(|c| (c.shop.dynamic_pricing_enabled, c.shop.price_decay_step_percent));
        let today = Self::current_utc_day();
        let step = (step_pct / 100.0).clamp(0.001, 0.5);
        self.runtime.mutate_if(|st| {
            let mut changed = false;
            if st.utc_day != today && !st.daily_sold.is_empty() {
                st.utc_day = today;
                st.daily_sold.clear();
                changed = true;
            }
            if enabled && step_pct > 0.0 {
                st.price_factors.retain(|_, factor| {
                    let diff = 1.0 - *factor;
                    if diff.abs() <= step {
                        changed = true;
                        false
                    } else {
                        *factor += diff.signum() * step;
                        changed = true;
                        true
                    }
                });
            }
            ((), changed)
        });
    }

    /// Сбрасывает все динамические коэффициенты цен магазина к `1.0` и возвращает число сброшенных позиций.
    pub fn reset_dynamic_prices(&self) -> usize {
        let cleared = self.runtime.mutate_if(|st| {
            let count = st.price_factors.len();
            if count == 0 {
                (0, false)
            } else {
                st.price_factors.clear();
                (count, true)
            }
        });
        if cleared > 0 {
            let _ = self.runtime.flush();
        }
        cleared
    }

    fn current_utc_day() -> u32 {
        let (y, m, d) = utc_date_ymd(unix_timestamp_secs());
        (y.max(0) as u32) * 10_000 + u32::from(m) * 100 + u32::from(d)
    }

    #[must_use]
    pub fn remaining_daily_quota(&self, player: ExaUuid, item: &ResolvedShopItem) -> Option<u32> {
        if item.daily_sell_limit == 0 {
            return None;
        }
        let today = Self::current_utc_day();
        let used = self.runtime.read(|st| {
            if st.utc_day != today {
                0
            } else {
                st.daily_sold
                    .get(&(player, item.item_key.clone()))
                    .copied()
                    .unwrap_or(0)
            }
        });
        Some(item.daily_sell_limit.saturating_sub(used))
    }

    fn record_daily_sold(&self, player: ExaUuid, item_key: &str, qty: u32) {
        if qty == 0 {
            return;
        }
        let today = Self::current_utc_day();
        let norm = normalize_item_key(item_key);
        self.runtime.mutate(|st| {
            if st.utc_day != today {
                st.utc_day = today;
                st.daily_sold.clear();
            }
            let entry = st.daily_sold.entry((player, norm)).or_insert(0);
            *entry = entry.saturating_add(qty);
        });
    }

    // =========================================================================
    // Глобальный буст продажи (`/eco boost`) + живой BossBar
    // =========================================================================

    #[must_use]
    pub fn active_sell_boost(&self) -> Option<GlobalSellBoost> {
        let now = unix_timestamp_secs();
        let boost = *self
            .active_boost
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        boost.filter(|b| b.ends_at > now)
    }

    pub async fn start_sell_boost(
        &self,
        server: &Server,
        multiplier: f64,
        duration_secs: u64,
    ) -> GlobalSellBoost {
        let now = unix_timestamp_secs();
        let clamped_mult = multiplier.clamp(1.05, 5.0);
        let dur = duration_secs.clamp(30, 86_400);
        let boost = GlobalSellBoost {
            multiplier: clamped_mult,
            started_at: now,
            ends_at: now.saturating_add(dur),
        };
        {
            let mut g = self
                .active_boost
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            *g = Some(boost);
        }

        let mult_s = format!("{:.2}", boost.multiplier);
        let time_s = format_duration_compact(Duration::from_secs(dur));
        let def_loc = self.i18n.default_locale();
        let title = self.i18n.tr(
            &def_loc,
            "shop.boost.bossbar",
            &[("mult", &mult_s), ("time", &time_s)],
        );
        self.bossbar
            .upsert(
                SELL_BOOST_BAR_ID,
                &title,
                1.0,
                BossBarColor::Yellow,
                BossBarDivision::NoDivision,
            )
            .await;

        let prefix = ExaPrefix::from_legacy(self.config.read(|c| c.general.prefix.clone()));
        for p in server.get_all_players() {
            let uid = ExaUuid::from_wit(p.get_id());
            let _ = self.bossbar.show_to(SELL_BOOST_BAR_ID, server, uid).await;
            let loc = self.player_langs.resolve_for_player(&p);
            let msg = self.i18n.tr(
                &loc,
                "shop.boost.started",
                &[("mult", &mult_s), ("time", &time_s)],
            );
            prefix.send(&p, &msg);
        }
        boost
    }

    pub async fn stop_sell_boost(&self, server: &Server) -> bool {
        let had = {
            let mut g = self
                .active_boost
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            g.take().is_some()
        };
        let _ = self.bossbar.remove_bar(SELL_BOOST_BAR_ID).await;
        if had {
            let prefix = ExaPrefix::from_legacy(self.config.read(|c| c.general.prefix.clone()));
            for p in server.get_all_players() {
                let loc = self.player_langs.resolve_for_player(&p);
                let msg = self.i18n.tr(&loc, "shop.boost.ended", &[]);
                prefix.send(&p, &msg);
            }
        }
        had
    }

    pub async fn tick_sell_boost(&self, server: &Server) {
        let boost = *self
            .active_boost
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(b) = boost else {
            return;
        };
        let now = unix_timestamp_secs();
        if now >= b.ends_at {
            let _ = self.stop_sell_boost(server).await;
            return;
        }
        let total = b.ends_at.saturating_sub(b.started_at).max(1) as f32;
        let rem = b.ends_at.saturating_sub(now);
        let progress = (rem as f32 / total).clamp(0.0, 1.0);
        let mult_s = format!("{:.2}", b.multiplier);
        let time_s = format_duration_compact(Duration::from_secs(rem));
        let def_loc = self.i18n.default_locale();
        let title = self.i18n.tr(
            &def_loc,
            "shop.boost.bossbar",
            &[("mult", &mult_s), ("time", &time_s)],
        );
        self.bossbar
            .upsert(
                SELL_BOOST_BAR_ID,
                &title,
                progress,
                BossBarColor::Yellow,
                BossBarDivision::NoDivision,
            )
            .await;
    }

    pub async fn on_player_join_boost(&self, server: &Server, uuid: ExaUuid) {
        if self.active_sell_boost().is_some() {
            let _ = self.bossbar.show_to(SELL_BOOST_BAR_ID, server, uuid).await;
        }
    }

    pub async fn resolve_sell_multiplier(&self, player: &Player) -> f64 {
        let tiers = self
            .config
            .read(|c| c.shop.sell_multipliers.clone());
        let mut best = 1.0f64;
        for (suffix, mult) in tiers {
            if mult <= best {
                continue;
            }
            let node = format!("sell.multiplier.{suffix}");
            if self.perms.has(player, &node).await {
                best = mult;
            }
        }
        if let Some(boost) = self.active_sell_boost() {
            best *= boost.multiplier;
        }
        best
    }

    /// Покупка `qty` единиц товара из магазина (переполнение гарантированно уходит в `Mailbox`).
    pub async fn buy_item(&self, player: &Player, item_key: &str, qty: u32) -> BuyOutcome {
        if qty == 0 || qty > 2304 {
            return BuyOutcome::InvalidQty;
        }
        let Some(item) = self.find_item(item_key) else {
            return BuyOutcome::NotBuyable;
        };
        if item.base_buy.is_none() {
            return BuyOutcome::NotBuyable;
        }
        let Some((total, _)) = self.simulate_bulk_buy(&item, qty) else {
            return BuyOutcome::InvalidQty;
        };

        let uuid = ExaUuid::from_wit(player.get_id());
        let reason = format!("shop buy {}x {}", qty, short_item_key(&item.item_key));
        if let Err(err) = self
            .ledger
            .withdraw_currency(uuid, item.currency.as_deref(), total, reason, None, false)
            .await
        {
            return match err {
                LedgerError::InsufficientFunds { have, need } => BuyOutcome::InsufficientFunds {
                    have,
                    need,
                    currency: item.currency.clone(),
                },
                LedgerError::AccountFrozen => BuyOutcome::Error("error.account_frozen".to_owned()),
                other => BuyOutcome::Error(other.to_string()),
            };
        }

        let mut remaining = qty;
        let mut mailed = false;
        let pinv = player.get_inventory();

        while remaining > 0 {
            let chunk = remaining.min(64) as u8;
            remaining -= u32::from(chunk);
            let stack = ItemStack::of(&item.item_key, chunk);
            if let Some(leftover) = pinv.give_item(stack, false).await
                && let Ok(Some(snap)) = ItemSnapshot::from_stack(&leftover).await
            {
                let _ = self.mailbox.deliver_item(
                    uuid,
                    snap,
                    MailSource::ShopOverflow,
                    format!("shop buy {}", short_item_key(&item.item_key)),
                );
                mailed = true;
            }
        }
        pinv.sync();
        self.apply_demand_delta(&item, qty, true);

        BuyOutcome::Bought {
            item_key: item.item_key,
            qty,
            total_cost: total,
            currency: item.currency,
            mailed_overflow: mailed,
        }
    }

    /// Продать конкретное количество (или все) одного предмета из инвентаря.
    pub async fn sell_item_from_inventory(
        &self,
        player: &Player,
        item_key: &str,
        max_qty: u32,
    ) -> Result<SellSummary, String> {
        let uuid = ExaUuid::from_wit(player.get_id());
        if self.ledger.is_frozen(uuid) {
            return Err("error.account_frozen".to_owned());
        }
        let Some(item) = self.find_item(item_key) else {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: None,
                skipped_quota: 0,
                skipped_unsellable: 0,
                multiplier: 1.0,
            });
        };
        let mult = self.resolve_sell_multiplier(player).await;
        if item.base_sell.is_none() {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: item.currency,
                skipped_quota: 0,
                skipped_unsellable: 0,
                multiplier: mult,
            });
        }

        let allowed = match self.remaining_daily_quota(uuid, &item) {
            Some(rem) => max_qty.min(rem),
            None => max_qty,
        };
        if allowed == 0 {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: item.currency,
                skipped_quota: max_qty,
                skipped_unsellable: 0,
                multiplier: mult,
            });
        }

        let pinv = player.get_inventory();
        let taken = take_vanilla_items(&pinv, &item.item_key, allowed)
            .await
            .map_err(|e| e.to_string())?;
        if taken == 0 {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: item.currency,
                skipped_quota: 0,
                skipped_unsellable: 0,
                multiplier: mult,
            });
        }

        let start_factor = self.current_price_factor(&item.item_key);
        let (payout, _) = self
            .simulate_bulk_sell(&item, start_factor, taken, mult)
            .unwrap_or((Money::ZERO, start_factor));
        let reason = format!("shop sell {}x {}", taken, short_item_key(&item.item_key));
        self.pay_seller_or_mailbox(uuid, item.currency.as_deref(), payout, reason)
            .await;

        if item.daily_sell_limit > 0 {
            self.record_daily_sold(uuid, &item.item_key, taken);
        }
        self.apply_demand_delta(&item, taken, false);

        Ok(SellSummary {
            total_items: taken,
            total_payout: payout,
            currency: item.currency,
            skipped_quota: 0,
            skipped_unsellable: 0,
            multiplier: mult,
        })
    }

    /// Продать предмет в основной руке (`/sell hand`).
    pub async fn sell_hand(&self, player: &Player) -> Result<SellSummary, String> {
        let uuid = ExaUuid::from_wit(player.get_id());
        if self.ledger.is_frozen(uuid) {
            return Err("error.account_frozen".to_owned());
        }
        // Вычисляем VIP-множитель ДО чтения руки, чтобы не делать permission-await поверх снимка руки.
        let mult = self.resolve_sell_multiplier(player).await;

        let pinv = player.get_inventory();
        let Some(hand_stack) = pinv.get_main_hand() else {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: None,
                skipped_quota: 0,
                skipped_unsellable: 0,
                multiplier: mult,
            });
        };
        let Some(snap) = ItemSnapshot::from_stack(&hand_stack)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: None,
                skipped_quota: 0,
                skipped_unsellable: 1,
                multiplier: mult,
            });
        };
        if !snap.is_vanilla_unmodified() {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: None,
                skipped_quota: 0,
                skipped_unsellable: snap.count(),
                multiplier: mult,
            });
        }
        let Some(key) = snap.normalized_item_id() else {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: None,
                skipped_quota: 0,
                skipped_unsellable: snap.count(),
                multiplier: mult,
            });
        };
        let Some(item) = self.find_item(&key) else {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: None,
                skipped_quota: 0,
                skipped_unsellable: snap.count(),
                multiplier: mult,
            });
        };
        if item.base_sell.is_none() {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: item.currency,
                skipped_quota: 0,
                skipped_unsellable: snap.count(),
                multiplier: mult,
            });
        }

        let have = snap.count();
        let allowed = match self.remaining_daily_quota(uuid, &item) {
            Some(rem) => have.min(rem),
            None => have,
        };
        if allowed == 0 {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: item.currency,
                skipped_quota: have,
                skipped_unsellable: 0,
                multiplier: mult,
            });
        }

        // Повторно верифицируем предмет в руке перед удалением (защита от выброса/переключения слота).
        let Some(verify_stack) = pinv.get_main_hand() else {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: item.currency,
                skipped_quota: 0,
                skipped_unsellable: 0,
                multiplier: mult,
            });
        };
        let Some(verify_snap) = ItemSnapshot::from_stack(&verify_stack)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: item.currency,
                skipped_quota: 0,
                skipped_unsellable: 0,
                multiplier: mult,
            });
        };
        if verify_snap.nbt != snap.nbt || pinv.get_main_hand().is_none() {
            return Ok(SellSummary {
                total_items: 0,
                total_payout: Money::ZERO,
                currency: item.currency,
                skipped_quota: 0,
                skipped_unsellable: 0,
                multiplier: mult,
            });
        }

        if allowed >= have {
            pinv.set_main_hand(None).await;
        } else {
            let leftover = (have - allowed).min(u32::from(u8::MAX)) as u8;
            let updated = snap.with_count(leftover);
            pinv.set_main_hand(updated.to_stack()).await;
        }
        pinv.sync();

        let start_factor = self.current_price_factor(&item.item_key);
        let (payout, _) = self
            .simulate_bulk_sell(&item, start_factor, allowed, mult)
            .unwrap_or((Money::ZERO, start_factor));
        let reason = format!("sell hand {}x {}", allowed, short_item_key(&item.item_key));
        self.pay_seller_or_mailbox(uuid, item.currency.as_deref(), payout, reason)
            .await;
        if item.daily_sell_limit > 0 {
            self.record_daily_sold(uuid, &item.item_key, allowed);
        }
        self.apply_demand_delta(&item, allowed, false);

        Ok(SellSummary {
            total_items: allowed,
            total_payout: payout,
            currency: item.currency,
            skipped_quota: have.saturating_sub(allowed),
            skipped_unsellable: 0,
            multiplier: mult,
        })
    }

    /// Продать все подходящие строго ванильные предметы из 36 слотов инвентаря (`/sell all`).
    pub async fn sell_all(&self, player: &Player) -> Result<SellSummary, String> {
        let uuid = ExaUuid::from_wit(player.get_id());
        if self.ledger.is_frozen(uuid) {
            return Err("error.account_frozen".to_owned());
        }
        let mult = self.resolve_sell_multiplier(player).await;
        let pinv = player.get_inventory();
        let inv = pinv.as_inventory();
        let slot_count = inv.get_storage_contents().len().min(36) as u32;

        let mut total_items = 0u32;
        let mut payouts_by_cur: BTreeMap<Option<String>, Money> = BTreeMap::new();
        let mut skipped_quota = 0u32;
        let mut sold_per_item: HashMap<String, (ResolvedShopItem, u32)> = HashMap::new();
        let mut factor_cursor: HashMap<String, f64> = HashMap::new();

        for slot_idx in 0..slot_count {
            let Some(stack) = inv.get_item(slot_idx) else {
                continue;
            };
            let Some(snap) = ItemSnapshot::from_stack(&stack)
                .await
                .map_err(|e| e.to_string())?
            else {
                continue;
            };
            if !snap.is_vanilla_unmodified() {
                continue;
            }
            let Some(key) = snap.normalized_item_id() else {
                continue;
            };
            let Some(item) = self.find_item(&key) else {
                continue;
            };
            if item.base_sell.is_none() {
                continue;
            }

            // Атомарно снимаем слот и перепроверяем его после await (защита от подмены/выброса).
            let Some(removed_stack) = inv.remove_item(slot_idx).await else {
                continue;
            };
            let Some(removed_snap) = ItemSnapshot::from_stack(&removed_stack)
                .await
                .map_err(|e| e.to_string())?
            else {
                inv.set_item(slot_idx, Some(removed_stack)).await;
                continue;
            };
            if !removed_snap.is_vanilla_unmodified()
                || removed_snap.normalized_item_id().as_deref() != Some(key.as_str())
            {
                inv.set_item(slot_idx, Some(removed_stack)).await;
                continue;
            }

            let have = removed_snap.count();
            let already_this_pass = sold_per_item.get(&key).map_or(0, |(_, c)| *c);
            let allowed = match self.remaining_daily_quota(uuid, &item) {
                Some(rem) => have.min(rem.saturating_sub(already_this_pass)),
                None => have,
            };
            if allowed == 0 {
                inv.set_item(slot_idx, Some(removed_stack)).await;
                skipped_quota = skipped_quota.saturating_add(have);
                continue;
            }

            if allowed < have {
                let left = (have - allowed).min(u32::from(u8::MAX)) as u8;
                inv.set_item(slot_idx, removed_snap.with_count(left).to_stack())
                    .await;
                skipped_quota = skipped_quota.saturating_add(have - allowed);
            }

            let cur_factor = factor_cursor
                .get(&key)
                .copied()
                .unwrap_or_else(|| self.current_price_factor(&item.item_key));
            if let Some((add_money, next_factor)) =
                self.simulate_bulk_sell(&item, cur_factor, allowed, mult)
            {
                factor_cursor.insert(key.clone(), next_factor);
                let bucket = payouts_by_cur
                    .entry(item.currency.clone())
                    .or_insert(Money::ZERO);
                *bucket = bucket.saturating_add(add_money);
                total_items = total_items.saturating_add(allowed);
                sold_per_item
                    .entry(key)
                    .and_modify(|(_, c)| *c = c.saturating_add(allowed))
                    .or_insert((item, allowed));
            }
        }

        let primary_payout = payouts_by_cur.get(&None).copied().unwrap_or(Money::ZERO);
        let single_cur = if payouts_by_cur.len() == 1 {
            payouts_by_cur.keys().next().cloned().flatten()
        } else {
            None
        };
        let display_payout = if payouts_by_cur.len() == 1 {
            payouts_by_cur.values().next().copied().unwrap_or(Money::ZERO)
        } else {
            primary_payout
        };

        if total_items > 0 {
            pinv.sync();
            let reason = format!("sell all ({total_items} items)");
            for (cur_opt, amt) in payouts_by_cur {
                self.pay_seller_or_mailbox(uuid, cur_opt.as_deref(), amt, reason.clone())
                    .await;
            }
            for (key, (item, qty)) in sold_per_item {
                if item.daily_sell_limit > 0 {
                    self.record_daily_sold(uuid, &key, qty);
                }
                self.apply_demand_delta(&item, qty, false);
            }
        }

        Ok(SellSummary {
            total_items,
            total_payout: display_payout,
            currency: single_cur,
            skipped_quota,
            skipped_unsellable: 0,
            multiplier: mult,
        })
    }

    // ========================================================================
    // GUI-экраны магазина: Категории, Витрина категории, Сундук-скупщик
    // ========================================================================

    pub async fn open_categories_gui(
        self: &Arc<Self>,
        gui: &Arc<GuiManager>,
        server: &Server,
        player: &Player,
    ) {
        let screen = ShopCategoriesScreen {
            shop: Arc::clone(self),
            gui: Arc::clone(gui),
        };
        gui.open(server, player, screen).await;
    }

    pub async fn open_category_gui(
        self: &Arc<Self>,
        gui: &Arc<GuiManager>,
        server: &Server,
        player: &Player,
        category_id: String,
    ) {
        let screen = ShopCategoryScreen {
            shop: Arc::clone(self),
            gui: Arc::clone(gui),
            category_id,
            page: std::sync::atomic::AtomicUsize::new(0),
        };
        gui.open(server, player, screen).await;
    }

    pub async fn open_sell_gui(
        self: &Arc<Self>,
        gui: &Arc<GuiManager>,
        server: &Server,
        player: &Player,
    ) {
        let screen = SellChestScreen {
            shop: Arc::clone(self),
            guard: EditableGuard::range(0..45),
            settled: AtomicBool::new(false),
        };
        gui.open(server, player, screen).await;
    }

    fn locale_of(&self, uuid: ExaUuid, player: Option<&Player>) -> String {
        if let Some(p) = player {
            self.player_langs.resolve_for_player(p)
        } else {
            self.player_langs
                .get_override(uuid)
                .unwrap_or_else(|| self.i18n.default_locale())
        }
    }
}

struct ShopCategoriesScreen {
    shop: Arc<ShopService>,
    gui: Arc<GuiManager>,
}

impl GuiScreen for ShopCategoriesScreen {
    fn screen_type(&self) -> Screen {
        Screen::Generic9x6
    }

    fn click_cooldown(&self) -> Option<Duration> {
        Some(Duration::from_millis(120))
    }

    fn title(&self, ctx: &GuiContext<'_>) -> TextComponent {
        let loc = self.shop.locale_of(ctx.player_uuid, None);
        legacy(&self.shop.i18n.tr(&loc, "shop.gui.title", &[]))
    }

    async fn render(&self, ctx: &GuiContext<'_>) -> Vec<(u32, GuiSlot)> {
        let loc = self.shop.locale_of(ctx.player_uuid, None);
        let cats = self.shop.categories();
        let bal = self
            .shop
            .ledger
            .balance(ctx.player_uuid)
            .await
            .unwrap_or(Money::ZERO);
        let bal_s = self.shop.ledger.format_money(bal);

        let mut out = Vec::with_capacity(32);
        let default_slots = [11u32, 13, 15, 20, 22, 24, 29, 31, 33];

        for (idx, cat) in cats.iter().enumerate() {
            let slot = cat
                .slot
                .filter(|&s| s < 45)
                .unwrap_or_else(|| *default_slots.get(idx).unwrap_or(&(10 + (idx as u32 % 35))));
            let count_s = cat.items.len().to_string();
            let spec = GuiItemSpec::new(normalize_item_key(&cat.icon), 1)
                .name(cat.title.clone())
                .add_lore(self.shop.i18n.tr(&loc, "shop.gui.cat_items", &[("count", &count_s)]))
                .add_lore(self.shop.i18n.tr(&loc, "shop.gui.click_open", &[]));
            out.push((slot, GuiSlot::Spec(spec)));
        }

        // Нижняя панель: Товары дня (45), баланс (49), быстрый переход в /sell gui (53)
        let deals = self.shop.daily_deals();
        if !deals.is_empty() {
            let cnt_s = deals.len().to_string();
            out.push((
                45,
                GuiSlot::Spec(
                    GuiItemSpec::new("minecraft:nether_star", 1)
                        .name(self.shop.i18n.tr(&loc, "shop.gui.daily_deals_btn", &[]))
                        .add_lore(self.shop.i18n.tr(
                            &loc,
                            "shop.gui.daily_deals_hint",
                            &[("count", &cnt_s)],
                        ))
                        .glint(true),
                ),
            ));
        }
        out.push((
            49,
            GuiSlot::Spec(
                GuiItemSpec::new("minecraft:gold_ingot", 1)
                    .name(self.shop.i18n.tr(&loc, "gui.balance_title", &[("balance", &bal_s)])),
            ),
        ));
        out.push((
            53,
            GuiSlot::Spec(
                GuiItemSpec::new("minecraft:hopper", 1)
                    .name(self.shop.i18n.tr(&loc, "shop.gui.sell_chest_btn", &[]))
                    .add_lore(self.shop.i18n.tr(&loc, "shop.gui.sell_chest_hint", &[])),
            ),
        ));

        out
    }

    async fn on_click(&self, ctx: &GuiClickContext<'_>) -> ClickOutcome {
        if !ctx.is_top_inventory() {
            return ClickOutcome::Cancel;
        }
        let clicked = ctx.raw_slot as u32;
        if clicked == 45 && !self.shop.daily_deals().is_empty() {
            return ClickOutcome::reopen(ShopDailyDealsScreen {
                shop: Arc::clone(&self.shop),
                gui: Arc::clone(&self.gui),
            });
        }
        if clicked == 53 {
            return ClickOutcome::reopen(SellChestScreen {
                shop: Arc::clone(&self.shop),
                guard: EditableGuard::range(0..45),
                settled: AtomicBool::new(false),
            });
        }

        let cats = self.shop.categories();
        let default_slots = [11u32, 13, 15, 20, 22, 24, 29, 31, 33];
        for (idx, cat) in cats.iter().enumerate() {
            let slot = cat
                .slot
                .filter(|&s| s < 45)
                .unwrap_or_else(|| *default_slots.get(idx).unwrap_or(&(10 + (idx as u32 % 35))));
            if slot == clicked {
                return ClickOutcome::reopen(ShopCategoryScreen {
                    shop: Arc::clone(&self.shop),
                    gui: Arc::clone(&self.gui),
                    category_id: cat.id.clone(),
                    page: std::sync::atomic::AtomicUsize::new(0),
                });
            }
        }
        ClickOutcome::Cancel
    }
}

/// Экран «Товаров дня» (до 7 позиций со скидкой на покупку и бонусом к продаже).
struct ShopDailyDealsScreen {
    shop: Arc<ShopService>,
    gui: Arc<GuiManager>,
}

impl GuiScreen for ShopDailyDealsScreen {
    fn screen_type(&self) -> Screen {
        Screen::Generic9x3
    }

    fn click_cooldown(&self) -> Option<Duration> {
        Some(Duration::from_millis(150))
    }

    fn title(&self, ctx: &GuiContext<'_>) -> TextComponent {
        let loc = self.shop.locale_of(ctx.player_uuid, None);
        legacy(&self.shop.i18n.tr(&loc, "shop.gui.daily_deals_title", &[]))
    }

    async fn render(&self, ctx: &GuiContext<'_>) -> Vec<(u32, GuiSlot)> {
        let loc = self.shop.locale_of(ctx.player_uuid, None);
        let deals = self.shop.daily_deals();
        let bal = self
            .shop
            .ledger
            .balance(ctx.player_uuid)
            .await
            .unwrap_or(Money::ZERO);
        let bal_s = self.shop.ledger.format_money(bal);
        let sell_mult = if let Some(p) = ctx.server.get_player_by_uuid(ctx.player_uuid.to_wit()) {
            self.shop.resolve_sell_multiplier(&p).await
        } else {
            1.0
        };
        let controls_lore = self.shop.i18n.tr_list(&loc, "shop.gui.lore_controls", &[]);
        let (disc_pct, bonus_pct) = self.shop.config.read(|c| {
            (
                c.shop.daily_deal_buy_discount_percent,
                c.shop.daily_deal_sell_bonus_percent,
            )
        });
        let disc_s = format!("{disc_pct:.0}");
        let bonus_s = format!("{bonus_pct:.0}");

        let mut canvas = GuiCanvas::new(3);
        let pane = GuiItemSpec::new("minecraft:gray_stained_glass_pane", 1).name(" ");
        canvas.fill_border(&pane);

        let slots = daily_deal_slots(deals.len());
        for (item, slot) in deals.iter().zip(slots) {
            let mut spec = GuiItemSpec::new(&item.item_key, 1)
                .name(format!("&6&l★ &f&l{}", short_item_key(&item.item_key)))
                .glint(true)
                .add_lore(self.shop.i18n.tr(
                    &loc,
                    "shop.gui.lore_daily_deal",
                    &[("discount", &disc_s), ("bonus", &bonus_s)],
                ));
            if let Some(buy_u) = self.shop.effective_buy_unit(item) {
                let p = self
                    .shop
                    .ledger
                    .format_currency(item.currency.as_deref(), buy_u);
                spec = spec.add_lore(self.shop.i18n.tr(&loc, "shop.gui.lore_buy", &[("price", &p)]));
            }
            if let Some(sell_u) = self.shop.effective_sell_unit(item, sell_mult) {
                let p = self
                    .shop
                    .ledger
                    .format_currency(item.currency.as_deref(), sell_u);
                spec = spec.add_lore(self.shop.i18n.tr(&loc, "shop.gui.lore_sell", &[("price", &p)]));
            }
            for line in &controls_lore {
                spec = spec.add_lore(line.clone());
            }
            canvas.set_spec(slot, spec);
        }

        canvas.set_spec(
            18,
            GuiItemSpec::new("minecraft:barrier", 1)
                .name(self.shop.i18n.tr(&loc, "gui.back", &[])),
        );
        canvas.set_spec(
            22,
            GuiItemSpec::new("minecraft:gold_ingot", 1)
                .name(self.shop.i18n.tr(&loc, "gui.balance_title", &[("balance", &bal_s)])),
        );
        canvas.build()
    }

    async fn on_click(&self, ctx: &GuiClickContext<'_>) -> ClickOutcome {
        if !ctx.is_top_inventory() {
            return ClickOutcome::Cancel;
        }
        let clicked = ctx.raw_slot as u32;
        if clicked == 18 {
            return ClickOutcome::reopen(ShopCategoriesScreen {
                shop: Arc::clone(&self.shop),
                gui: Arc::clone(&self.gui),
            });
        }
        let deals = self.shop.daily_deals();
        let slots = daily_deal_slots(deals.len());
        let Some(pos) = slots.iter().position(|&s| s == clicked) else {
            return ClickOutcome::Cancel;
        };
        let Some(item) = deals.get(pos).cloned() else {
            return ClickOutcome::Cancel;
        };
        let loc = self.shop.locale_of(ctx.player_uuid, Some(ctx.player));
        let prefix = ExaPrefix::from_legacy(self.shop.config.read(|c| c.general.prefix.clone()));
        match ctx.click_type {
            ClickType::Left | ClickType::ShiftLeft => {
                let qty = if matches!(ctx.click_type, ClickType::ShiftLeft) {
                    64
                } else {
                    1
                };
                send_shop_buy_feedback(
                    &self.shop,
                    ctx.player,
                    &loc,
                    &prefix,
                    self.shop.buy_item(ctx.player, &item.item_key, qty).await,
                );
                ClickOutcome::CancelAndRefresh
            }
            ClickType::Right | ClickType::ShiftRight => {
                let max_qty = if matches!(ctx.click_type, ClickType::ShiftRight) {
                    2304
                } else {
                    1
                };
                send_shop_sell_feedback(
                    &self.shop,
                    ctx.player,
                    &loc,
                    &prefix,
                    &item.item_key,
                    self.shop
                        .sell_item_from_inventory(ctx.player, &item.item_key, max_qty)
                        .await,
                );
                ClickOutcome::CancelAndRefresh
            }
            _ => ClickOutcome::Cancel,
        }
    }
}

fn daily_deal_slots(count: usize) -> Vec<u32> {
    match count {
        0 => Vec::new(),
        1 => vec![13],
        2 => vec![12, 14],
        3 => vec![11, 13, 15],
        4 => vec![10, 12, 14, 16],
        5 => vec![11, 12, 13, 14, 15],
        6 => vec![10, 11, 12, 14, 15, 16],
        _ => vec![10, 11, 12, 13, 14, 15, 16],
    }
}

fn send_shop_buy_feedback(
    shop: &ShopService,
    player: &Player,
    loc: &str,
    prefix: &ExaPrefix,
    outcome: BuyOutcome,
) {
    match outcome {
        BuyOutcome::Bought {
            item_key,
            qty,
            total_cost,
            currency,
            mailed_overflow,
        } => {
            let cost_s = shop
                .ledger
                .format_currency(currency.as_deref(), total_cost);
            let qty_s = qty.to_string();
            let msg = shop.i18n.tr(
                loc,
                "shop.bought",
                &[
                    ("qty", &qty_s),
                    ("item", short_item_key(&item_key)),
                    ("price", &cost_s),
                ],
            );
            prefix.send(player, &msg);
            if mailed_overflow {
                let ov = shop.i18n.tr(loc, "shop.bought_overflow", &[]);
                prefix.send(player, &ov);
            }
        }
        BuyOutcome::InsufficientFunds { need, currency, .. } => {
            let need_s = shop.ledger.format_currency(currency.as_deref(), need);
            let msg = shop
                .i18n
                .tr(loc, "error.insufficient_funds", &[("amount", &need_s)]);
            prefix.send(player, &msg);
        }
        BuyOutcome::NotBuyable => {
            let msg = shop.i18n.tr(loc, "shop.not_buyable", &[]);
            prefix.send(player, &msg);
        }
        BuyOutcome::InvalidQty => {
            let msg = shop.i18n.tr(loc, "error.invalid_number", &[]);
            prefix.send(player, &msg);
        }
        BuyOutcome::Error(err) => {
            let msg = if err.starts_with("error.") {
                shop.i18n.tr(loc, &err, &[])
            } else {
                shop.i18n.tr(loc, "error.ledger", &[("reason", &err)])
            };
            prefix.send(player, &msg);
        }
    }
}

fn send_shop_sell_feedback(
    shop: &ShopService,
    player: &Player,
    loc: &str,
    prefix: &ExaPrefix,
    item_key: &str,
    outcome: Result<SellSummary, String>,
) {
    match outcome {
        Ok(sum) if sum.total_items > 0 => {
            let qty_s = sum.total_items.to_string();
            let pay_s = shop
                .ledger
                .format_currency(sum.currency.as_deref(), sum.total_payout);
            let msg = shop.i18n.tr(
                loc,
                "shop.sold",
                &[
                    ("qty", &qty_s),
                    ("item", short_item_key(item_key)),
                    ("amount", &pay_s),
                ],
            );
            prefix.send(player, &msg);
        }
        Ok(sum) if sum.skipped_quota > 0 => {
            let msg = shop.i18n.tr(loc, "shop.quota_reached", &[]);
            prefix.send(player, &msg);
        }
        Ok(_) => {
            let msg = shop.i18n.tr(loc, "shop.nothing_to_sell", &[]);
            prefix.send(player, &msg);
        }
        Err(err) => {
            let msg = if err.starts_with("error.") {
                shop.i18n.tr(loc, &err, &[])
            } else {
                shop.i18n.tr(loc, "error.ledger", &[("reason", &err)])
            };
            prefix.send(player, &msg);
        }
    }
}

struct ShopCategoryScreen {
    shop: Arc<ShopService>,
    gui: Arc<GuiManager>,
    category_id: String,
    page: std::sync::atomic::AtomicUsize,
}

impl GuiScreen for ShopCategoryScreen {
    fn screen_type(&self) -> Screen {
        Screen::Generic9x6
    }

    fn click_cooldown(&self) -> Option<Duration> {
        Some(Duration::from_millis(150))
    }

    fn title(&self, ctx: &GuiContext<'_>) -> TextComponent {
        let loc = self.shop.locale_of(ctx.player_uuid, None);
        let cat_title = self
            .shop
            .categories()
            .into_iter()
            .find(|c| c.id.eq_ignore_ascii_case(&self.category_id))
            .map_or_else(|| self.category_id.clone(), |c| c.title);
        legacy(
            &self
                .shop
                .i18n
                .tr(&loc, "shop.gui.cat_title", &[("category", &cat_title)]),
        )
    }

    async fn render(&self, ctx: &GuiContext<'_>) -> Vec<(u32, GuiSlot)> {
        let loc = self.shop.locale_of(ctx.player_uuid, None);
        let items = self.shop.category_items(&self.category_id);
        let pg = Pagination::new(self.page.load(Ordering::Relaxed), 36, items.len());
        let clamped = pg.clamped_page();
        self.page.store(clamped, Ordering::Relaxed);

        let bal = self
            .shop
            .ledger
            .balance(ctx.player_uuid)
            .await
            .unwrap_or(Money::ZERO);
        let bal_s = self.shop.ledger.format_money(bal);

        let sell_mult = if let Some(p) = ctx.server.get_player_by_uuid(ctx.player_uuid.to_wit()) {
            self.shop.resolve_sell_multiplier(&p).await
        } else {
            1.0
        };
        let controls_lore = self.shop.i18n.tr_list(&loc, "shop.gui.lore_controls", &[]);

        let (disc_pct, bonus_pct) = self.shop.config.read(|c| {
            (
                c.shop.daily_deal_buy_discount_percent,
                c.shop.daily_deal_sell_bonus_percent,
            )
        });
        let disc_s = format!("{disc_pct:.0}");
        let bonus_s = format!("{bonus_pct:.0}");

        let mut out = Vec::with_capacity(48);
        for (idx, item) in items[pg.range()].iter().enumerate() {
            let slot = idx as u32;
            let factor = self.shop.current_price_factor(&item.item_key);
            let trend = if factor > 1.01 {
                format!(" &a▲ +{:.0}%", (factor - 1.0) * 100.0)
            } else if factor < 0.99 {
                format!(" &c▼ -{:.0}%", (1.0 - factor) * 100.0)
            } else {
                String::new()
            };
            let is_deal = self.shop.is_daily_deal(&item.item_key);
            let title_prefix = if is_deal { "&6&l★ " } else { "" };

            let mut spec = GuiItemSpec::new(&item.item_key, 1)
                .name(format!(
                    "{title_prefix}&f&l{}{trend}",
                    short_item_key(&item.item_key)
                ))
                .glint(is_deal);

            if is_deal {
                spec = spec.add_lore(self.shop.i18n.tr(
                    &loc,
                    "shop.gui.lore_daily_deal",
                    &[("discount", &disc_s), ("bonus", &bonus_s)],
                ));
            }
            if let Some(buy_u) = self.shop.effective_buy_unit(item) {
                let p = self
                    .shop
                    .ledger
                    .format_currency(item.currency.as_deref(), buy_u);
                spec = spec.add_lore(self.shop.i18n.tr(&loc, "shop.gui.lore_buy", &[("price", &p)]));
            }
            if let Some(sell_u) = self.shop.effective_sell_unit(item, sell_mult) {
                let p = self
                    .shop
                    .ledger
                    .format_currency(item.currency.as_deref(), sell_u);
                spec = spec.add_lore(self.shop.i18n.tr(&loc, "shop.gui.lore_sell", &[("price", &p)]));
            }
            if let Some(rem) = self.shop.remaining_daily_quota(ctx.player_uuid, item) {
                let rem_s = rem.to_string();
                let lim_s = item.daily_sell_limit.to_string();
                spec = spec.add_lore(self.shop.i18n.tr(
                    &loc,
                    "shop.gui.lore_quota",
                    &[("remaining", &rem_s), ("limit", &lim_s)],
                ));
            }
            for line in &controls_lore {
                spec = spec.add_lore(line.clone());
            }
            out.push((slot, GuiSlot::Spec(spec)));
        }

        // Навигация в ряду 5 (45..53)
        out.push((
            45,
            GuiSlot::Spec(
                GuiItemSpec::new("minecraft:barrier", 1)
                    .name(self.shop.i18n.tr(&loc, "gui.back", &[])),
            ),
        ));
        if pg.has_prev() {
            out.push((
                48,
                GuiSlot::Spec(
                    GuiItemSpec::new("minecraft:arrow", 1)
                        .name(self.shop.i18n.tr(&loc, "gui.prev", &[])),
                ),
            ));
        }
        out.push((
            49,
            GuiSlot::Spec(
                GuiItemSpec::new("minecraft:gold_ingot", 1)
                    .name(self.shop.i18n.tr(&loc, "gui.balance_title", &[("balance", &bal_s)])),
            ),
        ));
        if pg.has_next() {
            out.push((
                50,
                GuiSlot::Spec(
                    GuiItemSpec::new("minecraft:arrow", 1)
                        .name(self.shop.i18n.tr(&loc, "gui.next", &[])),
                ),
            ));
        }

        out
    }

    async fn on_click(&self, ctx: &GuiClickContext<'_>) -> ClickOutcome {
        if !ctx.is_top_inventory() {
            return ClickOutcome::Cancel;
        }
        let clicked = ctx.raw_slot as u32;
        if clicked == 45 {
            return ClickOutcome::reopen(ShopCategoriesScreen {
                shop: Arc::clone(&self.shop),
                gui: Arc::clone(&self.gui),
            });
        }
        let items = self.shop.category_items(&self.category_id);
        let pg = Pagination::new(self.page.load(Ordering::Relaxed), 36, items.len());
        if clicked == 48 && pg.has_prev() {
            self.page.store(pg.clamped_page() - 1, Ordering::Relaxed);
            return ClickOutcome::CancelAndRefresh;
        }
        if clicked == 50 && pg.has_next() {
            self.page.store(pg.clamped_page() + 1, Ordering::Relaxed);
            return ClickOutcome::CancelAndRefresh;
        }

        if clicked < 36 {
            let idx = pg.clamped_page() * 36 + (clicked as usize);
            let Some(item) = items.get(idx).cloned() else {
                return ClickOutcome::Cancel;
            };
            let loc = self.shop.locale_of(ctx.player_uuid, Some(ctx.player));
            let prefix = ExaPrefix::from_legacy(self.shop.config.read(|c| c.general.prefix.clone()));

            match ctx.click_type {
                ClickType::Left | ClickType::ShiftLeft => {
                    let qty = if matches!(ctx.click_type, ClickType::ShiftLeft) {
                        64
                    } else {
                        1
                    };
                    send_shop_buy_feedback(
                        &self.shop,
                        ctx.player,
                        &loc,
                        &prefix,
                        self.shop.buy_item(ctx.player, &item.item_key, qty).await,
                    );
                    return ClickOutcome::CancelAndRefresh;
                }
                ClickType::Right | ClickType::ShiftRight => {
                    let max_qty = if matches!(ctx.click_type, ClickType::ShiftRight) {
                        2304
                    } else {
                        1
                    };
                    send_shop_sell_feedback(
                        &self.shop,
                        ctx.player,
                        &loc,
                        &prefix,
                        &item.item_key,
                        self.shop
                            .sell_item_from_inventory(ctx.player, &item.item_key, max_qty)
                            .await,
                    );
                    return ClickOutcome::CancelAndRefresh;
                }
                ClickType::Middle => {
                    // Ввод точного количества покупки через ChatPromptManager!
                    let shop = Arc::clone(&self.shop);
                    let gui = Arc::clone(&self.gui);
                    let cat_id = self.category_id.clone();
                    let item_key = item.item_key.clone();
                    let prompt_text = shop.i18n.tr(
                        &loc,
                        "shop.prompt_buy_qty",
                        &[("item", short_item_key(&item_key))],
                    );
                    let req = PromptRequest::new(
                        ctx.player,
                        format!("{}{prompt_text}", prefix.raw()),
                        25,
                        move |pctx| {
                            let shop = Arc::clone(&shop);
                            let gui = Arc::clone(&gui);
                            let cat_id = cat_id.clone();
                            let item_key = item_key.clone();
                            async move {
                                let Some(player) = pctx.player() else {
                                    return;
                                };
                                let loc = shop.locale_of(pctx.player_uuid, Some(&player));
                                let prefix = ExaPrefix::from_legacy(
                                    shop.config.read(|c| c.general.prefix.clone()),
                                );
                                let Ok(qty) = pctx.message.trim().parse::<u32>() else {
                                    let msg = shop.i18n.tr(&loc, "error.invalid_number", &[]);
                                    prefix.send(&player, &msg);
                                    return;
                                };
                                send_shop_buy_feedback(
                                    &shop,
                                    &player,
                                    &loc,
                                    &prefix,
                                    shop.buy_item(&player, &item_key, qty).await,
                                );
                                shop.open_category_gui(&gui, &pctx.server, &player, cat_id)
                                    .await;
                            }
                        },
                    );
                    self.gui.prompts().ask(req).await;
                    return ClickOutcome::Cancel;
                }
                _ => return ClickOutcome::Cancel,
            }
        }

        ClickOutcome::Cancel
    }
}

/// Интерактивный сундук-скупщик (`/sell gui`): слоты `0..45` редактируемы, ряд `45..53` защищён.
struct SellChestScreen {
    shop: Arc<ShopService>,
    guard: EditableGuard,
    settled: AtomicBool,
}

impl SellChestScreen {
    async fn estimate_payout_and_snapshot(
        &self,
        uuid: ExaUuid,
        mult: f64,
        inv: &pumpkin_plugin_api::Inventory,
    ) -> (u32, Money, Vec<ItemSnapshot>) {
        let mut count = 0u32;
        let mut payout = Money::ZERO;
        let mut per_item: HashMap<String, u32> = HashMap::new();
        let mut factor_cursor: HashMap<String, f64> = HashMap::new();
        let mut all_snaps: Vec<ItemSnapshot> = Vec::new();

        for slot in 0..45u32 {
            let Some(stack) = inv.get_item(slot) else {
                continue;
            };
            let Ok(Some(snap)) = ItemSnapshot::from_stack(&stack).await else {
                continue;
            };
            all_snaps.push(snap.clone());
            if !snap.is_vanilla_unmodified() {
                continue;
            }
            let Some(key) = snap.normalized_item_id() else {
                continue;
            };
            let Some(item) = self.shop.find_item(&key) else {
                continue;
            };
            if item.base_sell.is_none() {
                continue;
            }
            let have = snap.count();
            let used_here = per_item.get(&key).copied().unwrap_or(0);
            let allowed = match self.shop.remaining_daily_quota(uuid, &item) {
                Some(rem) => have.min(rem.saturating_sub(used_here)),
                None => have,
            };
            if allowed > 0 {
                let cur_factor = factor_cursor
                    .get(&key)
                    .copied()
                    .unwrap_or_else(|| self.shop.current_price_factor(&item.item_key));
                if let Some((add, next_factor)) =
                    self.shop.simulate_bulk_sell(&item, cur_factor, allowed, mult)
                {
                    factor_cursor.insert(key.clone(), next_factor);
                    payout = payout.saturating_add(add);
                    count = count.saturating_add(allowed);
                    *per_item.entry(key).or_insert(0) += allowed;
                }
            }
        }
        (count, payout, all_snaps)
    }

    async fn return_all_items(&self, uuid: ExaUuid, server: &Server, inv: &pumpkin_plugin_api::Inventory) {
        let player_opt = server.get_player_by_uuid(uuid.to_wit());
        for slot in 0..45u32 {
            let Some(stack) = inv.remove_item(slot).await else {
                continue;
            };
            let Ok(Some(snap)) = ItemSnapshot::from_stack(&stack).await else {
                continue;
            };
            if let Some(ref player) = player_opt {
                let _ = self
                    .shop
                    .mailbox
                    .give_or_mail(player, &snap, MailSource::ShopOverflow, "sell gui return")
                    .await;
            } else {
                let _ = self.shop.mailbox.deliver_item(
                    uuid,
                    snap,
                    MailSource::ShopOverflow,
                    "sell gui disconnect return",
                );
            }
        }
        self.shop.clear_sell_escrow(uuid);
    }
}

impl GuiScreen for SellChestScreen {
    fn screen_type(&self) -> Screen {
        Screen::Generic9x6
    }

    fn policy(&self) -> ClickPolicy {
        ClickPolicy::Editable
    }

    fn title(&self, ctx: &GuiContext<'_>) -> TextComponent {
        let loc = self.shop.locale_of(ctx.player_uuid, None);
        legacy(&self.shop.i18n.tr(&loc, "shop.sell_gui.title", &[]))
    }

    async fn render(&self, ctx: &GuiContext<'_>) -> Vec<(u32, GuiSlot)> {
        let loc = self.shop.locale_of(ctx.player_uuid, None);
        let mult = if let Some(p) = ctx.server.get_player_by_uuid(ctx.player_uuid.to_wit()) {
            self.shop.resolve_sell_multiplier(&p).await
        } else {
            1.0
        };
        let (cnt, est) = if let Some(inv) = ctx.inventory {
            let (c, e, snaps) = self
                .estimate_payout_and_snapshot(ctx.player_uuid, mult, inv)
                .await;
            if !self.settled.load(Ordering::Acquire) {
                self.shop.sync_sell_escrow(ctx.player_uuid, snaps);
            }
            (c, e)
        } else {
            (0, Money::ZERO)
        };
        let est_s = self.shop.ledger.format_money(est);
        let cnt_s = cnt.to_string();

        let mut out = Vec::with_capacity(9);
        for s in 45..54u32 {
            out.push((
                s,
                GuiSlot::Spec(GuiItemSpec::new("minecraft:gray_stained_glass_pane", 1).name(" ")),
            ));
        }
        out.push((
            45,
            GuiSlot::Spec(
                GuiItemSpec::new("minecraft:red_concrete", 1)
                    .name(self.shop.i18n.tr(&loc, "shop.sell_gui.cancel", &[])),
            ),
        ));
        out.push((
            49,
            GuiSlot::Spec(
                GuiItemSpec::new("minecraft:emerald_block", 1)
                    .name(
                        self.shop
                            .i18n
                            .tr(&loc, "shop.sell_gui.confirm", &[("amount", &est_s)]),
                    )
                    .add_lore(
                        self.shop
                            .i18n
                            .tr(&loc, "shop.sell_gui.items_ready", &[("count", &cnt_s)]),
                    ),
            ),
        ));
        out
    }

    async fn on_click(&self, ctx: &GuiClickContext<'_>) -> ClickOutcome {
        match self.guard.check(ctx) {
            EditableCheck::AllowEditableSlot(_) | EditableCheck::AllowPlayerInv => {
                ClickOutcome::AllowAndRefresh
            }
            EditableCheck::BlockedCrossMove | EditableCheck::Outside => ClickOutcome::Cancel,
            EditableCheck::ProtectedTopSlot(45) => ClickOutcome::Close,
            EditableCheck::ProtectedTopSlot(49) => {
                if self.settled.swap(true, Ordering::AcqRel) {
                    return ClickOutcome::Cancel;
                }
                let uuid = ctx.player_uuid;
                let loc = self.shop.locale_of(uuid, Some(ctx.player));
                let prefix =
                    ExaPrefix::from_legacy(self.shop.config.read(|c| c.general.prefix.clone()));

                // Если счёт заморожен — не изымаем и не продаём, безопасно возвращаем все вещи.
                if self.shop.ledger.is_frozen(uuid) {
                    self.return_all_items(uuid, ctx.server, ctx.inventory).await;
                    let msg = self.shop.i18n.tr(&loc, "error.account_frozen", &[]);
                    prefix.send(ctx.player, &msg);
                    return ClickOutcome::Close;
                }

                let mult = self.shop.resolve_sell_multiplier(ctx.player).await;
                let mut total_items = 0u32;
                let mut payouts_by_cur: BTreeMap<Option<String>, Money> = BTreeMap::new();
                let mut sold_per_item: HashMap<String, (ResolvedShopItem, u32)> = HashMap::new();
                let mut factor_cursor: HashMap<String, f64> = HashMap::new();

                for slot in 0..45u32 {
                    let Some(stack) = ctx.inventory.remove_item(slot).await else {
                        continue;
                    };
                    let Ok(Some(snap)) = ItemSnapshot::from_stack(&stack).await else {
                        continue;
                    };

                    let sell_info = if snap.is_vanilla_unmodified() {
                        snap.normalized_item_id().and_then(|key| {
                            let item = self.shop.find_item(&key)?;
                            item.base_sell?;
                            let already = sold_per_item.get(&key).map_or(0, |(_, c)| *c);
                            let have = snap.count();
                            let allowed = match self.shop.remaining_daily_quota(uuid, &item) {
                                Some(rem) => have.min(rem.saturating_sub(already)),
                                None => have,
                            };
                            Some((key, item, have, allowed))
                        })
                    } else {
                        None
                    };

                    if let Some((key, item, have, allowed)) = sell_info
                        && allowed > 0
                        && let Some((add, next_factor)) = self.shop.simulate_bulk_sell(
                            &item,
                            factor_cursor
                                .get(&key)
                                .copied()
                                .unwrap_or_else(|| self.shop.current_price_factor(&item.item_key)),
                            allowed,
                            mult,
                        )
                    {
                        factor_cursor.insert(key.clone(), next_factor);
                        let bucket = payouts_by_cur
                            .entry(item.currency.clone())
                            .or_insert(Money::ZERO);
                        *bucket = bucket.saturating_add(add);
                        total_items = total_items.saturating_add(allowed);
                        sold_per_item
                            .entry(key)
                            .and_modify(|(_, c)| *c = c.saturating_add(allowed))
                            .or_insert((item, allowed));

                        if allowed < have {
                            let left_snap = snap.with_count((have - allowed).min(255) as u8);
                            let _ = self
                                .shop
                                .mailbox
                                .give_or_mail(
                                    ctx.player,
                                    &left_snap,
                                    MailSource::ShopOverflow,
                                    "sell gui quota overflow",
                                )
                                .await;
                        }
                    } else {
                        // Непродаваемый предмет — безопасно возвращаем игроку (или в Mailbox).
                        let _ = self
                            .shop
                            .mailbox
                            .give_or_mail(
                                ctx.player,
                                &snap,
                                MailSource::ShopOverflow,
                                "sell gui unsellable return",
                            )
                            .await;
                    }
                }

                if total_items > 0 {
                    let reason = format!("sell gui ({total_items} items)");
                    let formatted_parts: Vec<String> = payouts_by_cur
                        .iter()
                        .map(|(cur_opt, amt)| {
                            self.shop.ledger.format_currency(cur_opt.as_deref(), *amt)
                        })
                        .collect();
                    for (cur_opt, amt) in payouts_by_cur {
                        self.shop
                            .pay_seller_or_mailbox(uuid, cur_opt.as_deref(), amt, reason.clone())
                            .await;
                    }
                    for (key, (item, qty)) in sold_per_item {
                        if item.daily_sell_limit > 0 {
                            self.shop.record_daily_sold(uuid, &key, qty);
                        }
                        self.shop.apply_demand_delta(&item, qty, false);
                    }
                    let qty_s = total_items.to_string();
                    let pay_s = formatted_parts.join(" + ");
                    let msg = self.shop.i18n.tr(
                        &loc,
                        "shop.sell_all_done",
                        &[("qty", &qty_s), ("amount", &pay_s)],
                    );
                    prefix.send(ctx.player, &msg);
                } else {
                    let msg = self.shop.i18n.tr(&loc, "shop.nothing_to_sell", &[]);
                    prefix.send(ctx.player, &msg);
                }
                self.shop.clear_sell_escrow(uuid);
                ClickOutcome::Close
            }
            EditableCheck::ProtectedTopSlot(_) => ClickOutcome::Cancel,
        }
    }

    async fn on_close(&self, ctx: &GuiCloseContext<'_>) {
        if !self.settled.swap(true, Ordering::AcqRel) {
            self.return_all_items(ctx.player_uuid, ctx.server, &ctx.inventory)
                .await;
        }
    }
}

fn default_categories() -> Vec<ShopCategory> {
    vec![
        ShopCategory {
            id: "blocks".to_owned(),
            title: "&6&lBuilding Blocks".to_owned(),
            icon: "minecraft:stone_bricks".to_owned(),
            slot: Some(11),
            currency: None,
            items: vec![
                shop_entry("minecraft:cobblestone", Some("2.00"), Some("0.50"), 2304),
                shop_entry("minecraft:stone", Some("4.00"), Some("1.00"), 2304),
                shop_entry("minecraft:oak_log", Some("6.00"), Some("2.00"), 1152),
                shop_entry("minecraft:spruce_log", Some("6.00"), Some("2.00"), 1152),
                shop_entry("minecraft:glass", Some("5.00"), Some("1.50"), 1152),
                shop_entry("minecraft:obsidian", Some("65.00"), Some("20.00"), 256),
            ],
        },
        ShopCategory {
            id: "ores".to_owned(),
            title: "&b&lOres & Minerals".to_owned(),
            icon: "minecraft:diamond".to_owned(),
            slot: Some(13),
            currency: None,
            items: vec![
                shop_entry("minecraft:coal", Some("12.00"), Some("4.00"), 1152),
                shop_entry("minecraft:iron_ingot", Some("25.00"), Some("10.00"), 576),
                shop_entry("minecraft:gold_ingot", Some("40.00"), Some("16.00"), 576),
                shop_entry("minecraft:redstone", Some("10.00"), Some("3.50"), 1152),
                shop_entry("minecraft:lapis_lazuli", Some("14.00"), Some("5.00"), 1152),
                shop_entry("minecraft:emerald", Some("95.00"), Some("35.00"), 256),
                shop_entry("minecraft:diamond", Some("250.00"), Some("100.00"), 128),
                shop_entry("minecraft:netherite_ingot", Some("2500.00"), Some("900.00"), 16),
            ],
        },
        ShopCategory {
            id: "farming".to_owned(),
            title: "&a&lFarming & Food".to_owned(),
            icon: "minecraft:wheat".to_owned(),
            slot: Some(15),
            currency: None,
            items: vec![
                shop_entry("minecraft:wheat", Some("6.00"), Some("2.50"), 2304),
                shop_entry("minecraft:carrot", Some("5.00"), Some("2.00"), 2304),
                shop_entry("minecraft:potato", Some("5.00"), Some("2.00"), 2304),
                shop_entry("minecraft:sugar_cane", Some("6.00"), Some("2.00"), 2304),
                shop_entry("minecraft:cooked_beef", Some("15.00"), Some("5.00"), 576),
                shop_entry("minecraft:golden_carrot", Some("35.00"), Some("12.00"), 576),
            ],
        },
        ShopCategory {
            id: "misc".to_owned(),
            title: "&d&lRedstone & Misc".to_owned(),
            icon: "minecraft:ender_pearl".to_owned(),
            slot: Some(22),
            currency: None,
            items: vec![
                shop_entry("minecraft:ender_pearl", Some("45.00"), Some("12.00"), 256),
                shop_entry("minecraft:blaze_rod", Some("60.00"), Some("20.00"), 256),
                shop_entry("minecraft:gunpowder", Some("22.00"), Some("8.00"), 576),
                shop_entry("minecraft:slime_ball", Some("30.00"), Some("10.00"), 576),
                shop_entry("minecraft:hopper", Some("150.00"), Some("50.00"), 128),
                shop_entry("minecraft:experience_bottle", Some("75.00"), Some("20.00"), 256),
            ],
        },
    ]
}

fn shop_entry(
    key: &str,
    buy: Option<&str>,
    sell: Option<&str>,
    daily_limit: u32,
) -> ShopItem {
    ShopItem {
        item_key: key.to_owned(),
        buy_price: buy.map(str::to_owned),
        sell_price: sell.map(str::to_owned),
        min_price_multiplier: default_min_mult(),
        max_price_multiplier: default_max_mult(),
        elasticity: default_elasticity(),
        daily_sell_limit: daily_limit,
        slot: None,
        currency: None,
    }
}

fn daily_deal_hash(utc_day: u32, item_key: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ u64::from(utc_day);
    for &b in item_key.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 30;
    h = h.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    h ^= h >> 27;
    h = h.wrapping_mul(0x94d0_49bb_1331_11eb);
    h ^ (h >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dynamic_price_moves_and_decays() {
        let dir = std::env::temp_dir().join(format!(
            "exa_economy_shop_test_{}",
            unix_timestamp_secs()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let fs = Arc::new(PluginFs::new("ExaEconomy", dir));
        let cfg = Arc::new(JsonConfig::<EconomyConfig>::load(Arc::clone(&fs), "config.json"));
        let ledger = EconomyLedger::open(Arc::clone(&fs), Arc::clone(&cfg));
        let mailbox = MailboxService::open(Arc::clone(&fs), Arc::clone(&cfg));
        let bossbar = BossBarManager::new();
        let i18n = I18n::load(Arc::clone(&fs), &[], "en_us");
        let langs = PlayerLocaleStore::load(Arc::clone(&fs), Arc::clone(&i18n));
        let shop = ShopService::open(
            fs,
            cfg,
            ledger,
            mailbox,
            bossbar,
            i18n,
            langs,
            PermRegistry::new("ExaEconomy"),
        );

        let diamond = shop.find_item("diamond").expect("default diamond exists");
        let base_buy = shop.effective_buy_unit(&diamond).unwrap();
        shop.apply_demand_delta(&diamond, 64, true);
        let higher_buy = shop.effective_buy_unit(&diamond).unwrap();
        assert!(higher_buy > base_buy);

        for _ in 0..20 {
            shop.decay_dynamic_prices();
        }
        let decayed = shop.current_price_factor("minecraft:diamond");
        assert!((decayed - 1.0).abs() < 0.001);

        // Анти-арбитраж: оптовая покупка 2304 wheat + немедленная продажа с VIP-множителем x1.25 и x5.0
        // никогда не должна приносить прибыль (включая товары дня и глобальный буст).
        let wheat = shop.find_item("wheat").expect("default wheat exists");
        let (buy_cost, factor_after_buy) = shop.simulate_bulk_buy(&wheat, 2304).unwrap();
        let (sell_mvp, _) = shop
            .simulate_bulk_sell(&wheat, factor_after_buy, 2304, 1.25)
            .unwrap();
        let (sell_extreme, _) = shop
            .simulate_bulk_sell(&wheat, factor_after_buy, 2304, 5.0)
            .unwrap();
        assert!(sell_mvp < buy_cost, "MVP bulk buy+sell must not arbitrage");
        assert!(
            sell_extreme < buy_cost,
            "even 5x VIP multiplier must remain strictly below buy cost"
        );

        // Товары дня детерминированны в течение дня и не позволяют арбитраж.
        let deals = shop.daily_deals();
        assert_eq!(deals.len(), 3);
        let deals_again = shop.daily_deals();
        assert_eq!(
            deals.iter().map(|i| &i.item_key).collect::<Vec<_>>(),
            deals_again.iter().map(|i| &i.item_key).collect::<Vec<_>>()
        );
        for d in &deals {
            if let (Some(b), Some(s)) = (
                shop.effective_buy_unit(d),
                shop.effective_sell_unit(d, 5.0),
            ) {
                assert!(s < b, "daily deal sell price must stay strictly below buy price");
            }
        }
    }
}
