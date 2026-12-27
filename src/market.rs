use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use exa_core::prelude::*;
use pumpkin_plugin_api::player::Player;
use pumpkin_plugin_api::{ItemStack, ItemStackExt, Server};
use serde::{Deserialize, Serialize};

use crate::config::{EconomyConfig, matches_item_patterns, percent_to_bps};
use crate::item_util::{
    normalize_item_key, short_item_key, snapshot_contains_blacklisted, take_vanilla_items,
};
use crate::ledger::{EconomyLedger, LedgerError};
use crate::mailbox::{MailSource, MailboxService};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ListingCategory {
    All,
    Blocks,
    Combat,
    Tools,
    Resources,
    Food,
    Misc,
}

impl ListingCategory {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Blocks,
            Self::Blocks => Self::Combat,
            Self::Combat => Self::Tools,
            Self::Tools => Self::Resources,
            Self::Resources => Self::Food,
            Self::Food => Self::Misc,
            Self::Misc => Self::All,
        }
    }

    #[must_use]
    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::All => "market.cat.all",
            Self::Blocks => "market.cat.blocks",
            Self::Combat => "market.cat.combat",
            Self::Tools => "market.cat.tools",
            Self::Resources => "market.cat.resources",
            Self::Food => "market.cat.food",
            Self::Misc => "market.cat.misc",
        }
    }

    #[must_use]
    pub fn classify(item_key: &str) -> Self {
        let s = short_item_key(item_key).to_ascii_lowercase();
        if s.ends_with("_sword")
            || s.ends_with("_helmet")
            || s.ends_with("_chestplate")
            || s.ends_with("_leggings")
            || s.ends_with("_boots")
            || matches!(s.as_str(), "bow" | "crossbow" | "trident" | "shield" | "mace" | "totem_of_undying")
        {
            Self::Combat
        } else if s.ends_with("_pickaxe")
            || s.ends_with("_axe")
            || s.ends_with("_shovel")
            || s.ends_with("_hoe")
            || matches!(s.as_str(), "fishing_rod" | "shears" | "flint_and_steel" | "elytra")
        {
            Self::Tools
        } else if s.ends_with("_ingot")
            || s.ends_with("_nugget")
            || s.ends_with("_ore")
            || matches!(
                s.as_str(),
                "diamond"
                    | "emerald"
                    | "coal"
                    | "charcoal"
                    | "redstone"
                    | "lapis_lazuli"
                    | "quartz"
                    | "amethyst_shard"
                    | "netherite_scrap"
                    | "ancient_debris"
                    | "raw_iron"
                    | "raw_gold"
                    | "raw_copper"
            )
        {
            Self::Resources
        } else if matches!(
            s.as_str(),
            "apple"
                | "golden_apple"
                | "enchanted_golden_apple"
                | "bread"
                | "cooked_beef"
                | "cooked_porkchop"
                | "cooked_chicken"
                | "cooked_mutton"
                | "cooked_cod"
                | "cooked_salmon"
                | "golden_carrot"
                | "carrot"
                | "potato"
                | "baked_potato"
                | "melon_slice"
                | "pumpkin_pie"
                | "cake"
                | "cookie"
                | "sweet_berries"
                | "glow_berries"
        ) {
            Self::Food
        } else if s.ends_with("_log")
            || s.ends_with("_planks")
            || s.ends_with("_stone")
            || s.ends_with("_bricks")
            || s.ends_with("_concrete")
            || s.ends_with("_wool")
            || s.ends_with("_glass")
            || s.ends_with("_terracotta")
            || matches!(
                s.as_str(),
                "stone" | "cobblestone" | "deepslate" | "cobbled_deepslate" | "dirt" | "sand" | "gravel" | "obsidian" | "crying_obsidian"
            )
        {
            Self::Blocks
        } else {
            Self::Misc
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListingSort {
    Newest,
    PriceAsc,
    PriceDesc,
    EndingSoon,
}

impl ListingSort {
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Newest => Self::PriceAsc,
            Self::PriceAsc => Self::PriceDesc,
            Self::PriceDesc => Self::EndingSoon,
            Self::EndingSoon => Self::Newest,
        }
    }

    #[must_use]
    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::Newest => "market.sort.newest",
            Self::PriceAsc => "market.sort.price_asc",
            Self::PriceDesc => "market.sort.price_desc",
            Self::EndingSoon => "market.sort.ending_soon",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ListingStatus {
    Active,
    /// Кратковременный резерв до завершения списания средств (при краше откатывается в `Active`).
    Buying { buyer: ExaUuid },
    /// Средства покупателя списаны: при краше предмет гарантированно доставляется покупателю,
    /// а невыплаченный `seller_payout` — продавцу на почту.
    Paid {
        buyer: ExaUuid,
        seller_payout: Money,
        seller_paid: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Listing {
    pub id: u64,
    pub seller: ExaUuid,
    pub seller_name: String,
    pub item: ItemSnapshot,
    pub item_key: String,
    pub item_label: String,
    pub category: ListingCategory,
    pub price: Money,
    pub created_at: u64,
    pub expires_at: u64,
    pub status: ListingStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub ts: u64,
    pub kind: String,
    pub seller: ExaUuid,
    pub seller_name: String,
    pub buyer: ExaUuid,
    pub buyer_name: String,
    pub item_key: String,
    pub qty: u32,
    pub total_price: Money,
    pub fee: Money,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ListingsData {
    listings: Vec<Listing>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct HistoryData {
    records: Vec<HistoryRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuyOrder {
    pub id: u64,
    pub buyer: ExaUuid,
    pub buyer_name: String,
    pub item_key: String,
    pub total_qty: u32,
    pub remaining_qty: u32,
    pub unit_price: Money,
    pub escrow_remaining: Money,
    pub created_at: u64,
    pub expires_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OrdersData {
    orders: Vec<BuyOrder>,
}

#[derive(Debug, Clone)]
pub enum MarketError {
    EmptyHand,
    BlacklistedItem,
    BlacklistedWorld,
    InvalidItem,
    InvalidPrice { min: Money, max: Money },
    InvalidQuantity { max: u32 },
    LimitReached { limit: usize },
    NotFound,
    AlreadySold,
    OwnDeal,
    NotOwner,
    NoMatchingVanillaItems,
    Ledger(LedgerError),
    Storage(String),
}

impl fmt::Display for MarketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyHand => f.write_str("hand is empty"),
            Self::BlacklistedItem => f.write_str("item is blacklisted"),
            Self::BlacklistedWorld => f.write_str("world is blacklisted"),
            Self::InvalidItem => f.write_str("invalid item"),
            Self::InvalidPrice { .. } => f.write_str("price out of allowed bounds"),
            Self::InvalidQuantity { .. } => f.write_str("invalid quantity"),
            Self::LimitReached { limit } => write!(f, "active limit reached ({limit})"),
            Self::NotFound => f.write_str("not found"),
            Self::AlreadySold => f.write_str("already sold or locked"),
            Self::OwnDeal => f.write_str("cannot trade with yourself"),
            Self::NotOwner => f.write_str("not owner"),
            Self::NoMatchingVanillaItems => f.write_str("no matching vanilla unmodified items"),
            Self::Ledger(e) => write!(f, "{e}"),
            Self::Storage(s) => f.write_str(s),
        }
    }
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct BuyOutcome {
    pub listing: Listing,
    pub tax: Money,
    pub delivered_to_inventory: bool,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct OrderFillOutcome {
    pub order_id: u64,
    pub item_key: String,
    pub filled_qty: u32,
    pub remaining_qty: u32,
    pub gross: Money,
    pub net: Money,
    pub tax: Money,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PriceStats {
    pub sales_count: usize,
    pub avg_unit_price: Money,
    pub min_unit_price: Money,
    pub max_unit_price: Money,
    pub last_unit_price: Money,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchEntry {
    pub item_key: String,
    pub max_unit_price: Money,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct WatchlistData {
    by_player: HashMap<ExaUuid, Vec<WatchEntry>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OfflineSummary {
    pub ah_sold_count: u32,
    pub ah_earned: Money,
    pub order_fills_count: u32,
    pub order_items_received: u32,
}

impl OfflineSummary {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ah_sold_count == 0 && self.order_fills_count == 0
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct OfflineSummariesData {
    entries: HashMap<ExaUuid, OfflineSummary>,
}

/// Хранилище оффлайн-сводок по продажам на аукционе и исполненным заказам на скупку (`market/offline_summaries.bin`).
pub struct OfflineSummaryStore {
    store: Arc<DirtyStore<OfflineSummariesData>>,
}

impl OfflineSummaryStore {
    #[must_use]
    pub fn open(fs: Arc<PluginFs>) -> Arc<Self> {
        let store = DirtyStore::<OfflineSummariesData>::load(
            fs,
            "market/offline_summaries.bin",
            StorageFormat::Binary,
        );
        Arc::new(Self { store })
    }

    pub fn register_autosave(&self, app: &ExaApp<EconomyConfig>) {
        app.track_dirty(&self.store, Some(20 * 30));
    }

    pub fn flush(&self) {
        let _ = self.store.flush();
    }

    pub fn record_ah_sale(&self, seller: ExaUuid, net: Money) {
        self.store.mutate(|d| {
            let entry = d.entries.entry(seller).or_default();
            entry.ah_sold_count = entry.ah_sold_count.saturating_add(1);
            entry.ah_earned = entry.ah_earned.saturating_add(net);
        });
    }

    pub fn record_order_fill(&self, buyer: ExaUuid, qty: u32) {
        self.store.mutate(|d| {
            let entry = d.entries.entry(buyer).or_default();
            entry.order_fills_count = entry.order_fills_count.saturating_add(1);
            entry.order_items_received = entry.order_items_received.saturating_add(qty);
        });
    }

    /// Атомарно забирает и очищает накопленную оффлайн-сводку игрока (вызывается при входе на сервер).
    #[must_use]
    pub fn take(&self, player: ExaUuid) -> Option<OfflineSummary> {
        let out = self.store.mutate_if(|d| match d.entries.remove(&player) {
            Some(summary) if !summary.is_empty() => (Some(summary), true),
            Some(_) => (None, true),
            None => (None, false),
        });
        if out.is_some() {
            let _ = self.store.flush();
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct MarketMetrics24h {
    pub active_listings: usize,
    pub sales_24h: usize,
    pub volume_24h: Money,
    /// Топ-3 наиболее торгуемых предмета за последние 24 часа: `(item_key, volume, qty)`.
    pub top_items_24h: Vec<(String, Money, u32)>,
}

/// Сервис аукциона мгновенного выкупа (`/ah` Buy-Now) + история сделок + авто-истечение + watchlist.
pub struct AuctionService {
    app: Arc<ExaApp<EconomyConfig>>,
    ledger: Arc<EconomyLedger>,
    mailbox: Arc<MailboxService>,
    offline: Arc<OfflineSummaryStore>,
    listings: Arc<DirtyStore<ListingsData>>,
    history: Arc<DirtyStore<HistoryData>>,
    watchlist: Arc<DirtyStore<WatchlistData>>,
    next_id: AtomicU64,
}

impl AuctionService {
    #[must_use]
    pub fn open(
        app: Arc<ExaApp<EconomyConfig>>,
        ledger: Arc<EconomyLedger>,
        mailbox: Arc<MailboxService>,
        offline: Arc<OfflineSummaryStore>,
    ) -> Arc<Self> {
        let listings = DirtyStore::<ListingsData>::load(
            Arc::clone(&app.fs),
            "market/listings.bin",
            StorageFormat::Binary,
        );
        let history = DirtyStore::<HistoryData>::load(
            Arc::clone(&app.fs),
            "market/history.bin",
            StorageFormat::Binary,
        );
        let watchlist = DirtyStore::<WatchlistData>::load(
            Arc::clone(&app.fs),
            "market/watchlist.bin",
            StorageFormat::Binary,
        );

        // Crash recovery:
        // - `Buying` (краш до подтверждения оплаты) безопасно возвращаем в `Active` (исключает бесплатный предмет).
        // - `Paid` (деньги уже списаны) доставляем предмет покупателю и при необходимости выплату продавцу в Mailbox.
        let mut reverted_buying = 0usize;
        let recovered_paid: Vec<(ExaUuid, Money, bool, Listing)> = listings.mutate(|data| {
            let mut paid_out = Vec::new();
            data.listings.retain_mut(|l| match l.status {
                ListingStatus::Active => true,
                ListingStatus::Buying { .. } => {
                    l.status = ListingStatus::Active;
                    reverted_buying += 1;
                    true
                }
                ListingStatus::Paid {
                    buyer,
                    seller_payout,
                    seller_paid,
                } => {
                    paid_out.push((buyer, seller_payout, seller_paid, l.clone()));
                    false
                }
            });
            paid_out
        });
        if reverted_buying > 0 || !recovered_paid.is_empty() {
            let currency_id = app.config.read(|c| c.ledger.currency.id.clone());
            for (buyer, seller_payout, seller_paid, listing) in &recovered_paid {
                if !seller_paid && seller_payout.is_positive() {
                    let _ = mailbox.deliver_currency(
                        listing.seller,
                        *seller_payout,
                        currency_id.clone(),
                        MailSource::FailedRefund,
                        format!("crash recovery AH sale #{}", listing.id),
                    );
                }
                let _ = mailbox.deliver_item(
                    *buyer,
                    listing.item.clone(),
                    MailSource::AuctionPurchase,
                    format!("crash recovery AH #{}", listing.id),
                );
            }
            let _ = listings.flush();
            tracing::warn!(
                plugin = "ExaEconomy",
                reverted_buying,
                recovered_paid = recovered_paid.len(),
                "completed auction crash recovery"
            );
        }

        let max_existing = listings.read(|d| d.listings.iter().map(|l| l.id).max().unwrap_or(0));
        let seed = max_existing.saturating_add(1).max(1);

        Arc::new(Self {
            app,
            ledger,
            mailbox,
            offline,
            listings,
            history,
            watchlist,
            next_id: AtomicU64::new(seed),
        })
    }

    pub fn register_autosave(&self, app: &ExaApp<EconomyConfig>) {
        app.track_dirty(&self.listings, Some(20 * 30));
        app.track_dirty(&self.history, Some(20 * 60));
        app.track_dirty(&self.watchlist, Some(20 * 60));
    }

    async fn resolve_limit(&self, player: &Player) -> usize {
        let (default_limit, mut tiers) = self
            .app
            .config
            .read(|c| (c.auction.default_limit, c.auction.limit_tiers.clone()));
        tiers.sort_unstable();
        tiers.reverse();
        let mut best = default_limit;
        for tier in tiers {
            if tier <= best {
                break;
            }
            let node = self.app.perms.node(&format!("ah.limit.{tier}"));
            if player.has_permission(node).await {
                best = tier;
                break;
            }
        }
        best
    }

    pub fn count_by_seller(&self, seller: ExaUuid) -> usize {
        let now = unix_timestamp_secs();
        self.listings.read(|d| {
            d.listings
                .iter()
                .filter(|l| {
                    l.seller == seller
                        && l.status == ListingStatus::Active
                        && l.expires_at > now
                })
                .count()
        })
    }

    /// Выставляет предмет из основной руки игрока на аукцион Buy-Now.
    pub async fn create_listing(
        &self,
        player: &Player,
        price: Money,
        duration_hours_opt: Option<u64>,
    ) -> Result<(Listing, Money), MarketError> {
        let world_name = player.get_world().get_name();
        let (min_p, max_p, def_h, max_h, fee_flat, fee_pct, blacklisted_items, blacklisted_worlds) =
            self.app.config.read(|c| {
                let cur = &c.ledger.currency;
                (
                    cur.parse_amount(&c.auction.min_price)
                        .unwrap_or(Money::from_minor(1)),
                    cur.parse_amount(&c.auction.max_price)
                        .unwrap_or(Money::from_minor(5_000_000_000)),
                    c.auction.default_duration_hours.max(1),
                    c.auction.max_duration_hours.max(1),
                    cur.parse_amount(&c.auction.listing_fee_flat)
                        .unwrap_or(Money::ZERO),
                    c.auction.listing_fee_percent,
                    c.auction.blacklisted_items.clone(),
                    c.auction.blacklisted_worlds.clone(),
                )
            });

        if blacklisted_worlds
            .iter()
            .any(|w| w.eq_ignore_ascii_case(&world_name))
        {
            return Err(MarketError::BlacklistedWorld);
        }

        if price < min_p || price > max_p || !price.is_positive() {
            return Err(MarketError::InvalidPrice {
                min: min_p,
                max: max_p,
            });
        }

        let seller_uuid = ExaUuid::from_wit(player.get_id());
        let limit = self.resolve_limit(player).await;
        if self.count_by_seller(seller_uuid) >= limit {
            return Err(MarketError::LimitReached { limit });
        }
        let tax_exempt = player
            .has_permission(self.app.perms.node("tax.exempt"))
            .await;
        let fee = if tax_exempt {
            Money::ZERO
        } else {
            let pct_fee = price
                .checked_bps_ceil(percent_to_bps(fee_pct))
                .unwrap_or(Money::ZERO);
            fee_flat.saturating_add(pct_fee)
        };

        // Читаем и валидируем предмет уже ПОСЛЕ всех permission-await, чтобы исключить окно подмены руки.
        let pinv = player.get_inventory();
        let Some(hand_stack) = pinv.get_main_hand() else {
            return Err(MarketError::EmptyHand);
        };
        let Some(snap) = ItemSnapshot::from_stack(&hand_stack)
            .await
            .map_err(|e| MarketError::Storage(e.to_string()))?
        else {
            return Err(MarketError::EmptyHand);
        };
        let Some(item_key) = snap.normalized_item_id() else {
            return Err(MarketError::InvalidItem);
        };
        if snapshot_contains_blacklisted(&snap, &blacklisted_items) {
            return Err(MarketError::BlacklistedItem);
        }

        // Финальная синхронная проверка, что предмет не исчез/не сменился за время from_stack.
        let Some(verify_stack) = pinv.get_main_hand() else {
            return Err(MarketError::EmptyHand);
        };
        let Some(verify_snap) = ItemSnapshot::from_stack(&verify_stack)
            .await
            .map_err(|e| MarketError::Storage(e.to_string()))?
        else {
            return Err(MarketError::EmptyHand);
        };
        if verify_snap.nbt != snap.nbt || pinv.get_main_hand().is_none() {
            return Err(MarketError::EmptyHand);
        }

        // Сначала изымаем предмет из руки, затем перепроверяем лимит и списываем комиссию.
        // При любом отказе — немедленно возвращаем предмет в инвентарь или Mailbox.
        pinv.set_main_hand(None).await;
        pinv.sync();

        if self.count_by_seller(seller_uuid) >= limit {
            let _ = self
                .mailbox
                .give_or_mail(player, &snap, MailSource::AuctionCancelled, "listing limit race")
                .await;
            return Err(MarketError::LimitReached { limit });
        }

        if fee.is_positive() {
            if let Err(err) = self
                .ledger
                .withdraw(seller_uuid, fee, format!("ah listing fee ({item_key})"), None)
                .await
            {
                let _ = self
                    .mailbox
                    .give_or_mail(player, &snap, MailSource::AuctionCancelled, "listing fee failed")
                    .await;
                return Err(MarketError::Ledger(err));
            }
            self.ledger.collect_tax("auction", fee);
        }

        let hours = duration_hours_opt.unwrap_or(def_h).clamp(1, max_h);
        let now = unix_timestamp_secs();
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let listing = Listing {
            id,
            seller: seller_uuid,
            seller_name: player.get_name(),
            item_label: snap.short_label(),
            category: ListingCategory::classify(&item_key),
            item_key,
            item: snap,
            price,
            created_at: now,
            expires_at: now.saturating_add(hours.saturating_mul(3600)),
            status: ListingStatus::Active,
        };

        self.listings.mutate(|d| d.listings.push(listing.clone()));
        let _ = self.listings.flush();
        Ok((listing, fee))
    }

    /// Атомарно выкупает лот `listing_id` (защита от конкурентного двойного выкупа).
    pub async fn buy_listing(
        &self,
        server: &Server,
        buyer: &Player,
        listing_id: u64,
    ) -> Result<BuyOutcome, MarketError> {
        let buyer_uuid = ExaUuid::from_wit(buyer.get_id());
        let buyer_name = buyer.get_name();
        let now = unix_timestamp_secs();

        // 1. Атомарный переход Active -> Buying { buyer } ТОЛЬКО в памяти (на диск не сбрасываем до оплаты).
        let locked = self.listings.mutate(|data| {
            let Some(l) = data.listings.iter_mut().find(|l| l.id == listing_id) else {
                return Err(MarketError::NotFound);
            };
            if l.status != ListingStatus::Active || l.expires_at <= now {
                return Err(MarketError::AlreadySold);
            }
            if l.seller == buyer_uuid {
                return Err(MarketError::OwnDeal);
            }
            l.status = ListingStatus::Buying { buyer: buyer_uuid };
            Ok(l.clone())
        })?;

        let sales_tax_pct = self.app.config.read(|c| c.auction.sales_tax_percent);
        let seller_exempt = if let Some(sp) = server.get_player_by_uuid(locked.seller.to_wit()) {
            sp.has_permission(self.app.perms.node("tax.exempt")).await
        } else {
            false
        };
        let fee_bps = if seller_exempt {
            0
        } else {
            percent_to_bps(sales_tax_pct)
        };
        let (net, tax) = locked
            .price
            .checked_split_fee(fee_bps)
            .unwrap_or((locked.price, Money::ZERO));

        // 2. Списываем полную цену с покупателя
        if let Err(err) = self
            .ledger
            .withdraw(
                buyer_uuid,
                locked.price,
                format!("ah buy #{} ({})", locked.id, locked.item_key),
                None,
            )
            .await
        {
            // Откат статуса обратно в Active
            self.listings.mutate(|data| {
                if let Some(l) = data.listings.iter_mut().find(|l| l.id == listing_id) {
                    l.status = ListingStatus::Active;
                }
            });
            return Err(MarketError::Ledger(err));
        }

        // 3. Фиксируем факт оплаты на диск (`Paid`): при краше после этой точки оба участника защищены.
        if tax.is_positive() {
            self.ledger.collect_tax("auction", tax);
        }
        self.listings.mutate(|data| {
            if let Some(l) = data.listings.iter_mut().find(|l| l.id == listing_id) {
                l.status = ListingStatus::Paid {
                    buyer: buyer_uuid,
                    seller_payout: net,
                    seller_paid: false,
                };
            }
        });
        let _ = self.listings.flush();

        // 4. Выплачиваем продавцу (при отказе счёта — безопасно в Mailbox)
        let currency_id = self.app.config.read(|c| c.ledger.currency.id.clone());
        if net.is_positive()
            && let Err(err) = self
                .ledger
                .deposit(
                    locked.seller,
                    net,
                    format!("ah sale #{} to {buyer_name}", locked.id),
                    None,
                )
                .await
        {
            tracing::warn!(
                plugin = "ExaEconomy",
                listing = locked.id,
                seller = %locked.seller,
                error = %err,
                "seller deposit failed after AH sale; routing payout to mailbox"
            );
            let _ = self.mailbox.deliver_currency(
                locked.seller,
                net,
                currency_id,
                MailSource::FailedRefund,
                format!("AH sale #{}", locked.id),
            );
        }

        // Отмечаем выплату продавцу завершённой перед доставкой покупателю.
        self.listings.mutate(|data| {
            if let Some(l) = data.listings.iter_mut().find(|l| l.id == listing_id) {
                l.status = ListingStatus::Paid {
                    buyer: buyer_uuid,
                    seller_payout: net,
                    seller_paid: true,
                };
            }
        });
        let _ = self.listings.flush();

        // 5. Доставляем предмет покупателю (в инвентарь, либо гарантированно в Mailbox)
        let delivered_to_inventory = self
            .mailbox
            .give_or_mail(
                buyer,
                &locked.item,
                MailSource::AuctionPurchase,
                format!("AH #{} from {}", locked.id, locked.seller_name),
            )
            .await
            .unwrap_or(false);

        // 6. Удаляем завершённый лот с диска только после доставки и выплаты
        self.listings.mutate(|data| {
            data.listings.retain(|l| l.id != listing_id);
        });
        let _ = self.listings.flush();

        // 6. История сделок
        let max_hist = self.app.config.read(|c| c.auction.max_history_records.max(10));
        self.history.mutate(|h| {
            h.records.push(HistoryRecord {
                ts: unix_timestamp_secs(),
                kind: "auction".to_owned(),
                seller: locked.seller,
                seller_name: locked.seller_name.clone(),
                buyer: buyer_uuid,
                buyer_name: buyer_name.clone(),
                item_key: locked.item_key.clone(),
                qty: locked.item.count(),
                total_price: locked.price,
                fee: tax,
            });
            if h.records.len() > max_hist {
                let excess = h.records.len() - max_hist;
                h.records.drain(0..excess);
            }
        });

        // 7. Уведомляем продавца, если он онлайн, иначе пишем в оффлайн-сводку
        if let Some(seller_p) = server.get_player_by_uuid(locked.seller.to_wit()) {
            let loc = self.app.player_langs.resolve_for_player(&seller_p);
            let net_str = self.ledger.format_money(net);
            let msg = self.app.i18n.tr(
                &loc,
                "ah.notify.sold",
                &[
                    ("item", &locked.item_label),
                    ("buyer", &buyer_name),
                    ("amount", &net_str),
                ],
            );
            self.app.prefix().send(&seller_p, &msg);
        } else {
            self.offline.record_ah_sale(locked.seller, net);
        }

        Ok(BuyOutcome {
            listing: locked,
            tax,
            delivered_to_inventory,
        })
    }

    pub async fn cancel_listing(
        &self,
        player: &Player,
        listing_id: u64,
        is_admin: bool,
    ) -> Result<Listing, MarketError> {
        let actor = ExaUuid::from_wit(player.get_id());
        let removed = self.listings.mutate(|data| {
            let Some(pos) = data.listings.iter().position(|l| l.id == listing_id) else {
                return Err(MarketError::NotFound);
            };
            let l = &data.listings[pos];
            if l.status != ListingStatus::Active {
                return Err(MarketError::AlreadySold);
            }
            if !is_admin && l.seller != actor {
                return Err(MarketError::NotOwner);
            }
            Ok(data.listings.remove(pos))
        })?;
        let _ = self.listings.flush();

        if removed.seller == actor {
            let _ = self
                .mailbox
                .give_or_mail(
                    player,
                    &removed.item,
                    MailSource::AuctionCancelled,
                    format!("AH cancelled #{}", removed.id),
                )
                .await;
        } else {
            let _ = self.mailbox.deliver_item(
                removed.seller,
                removed.item.clone(),
                MailSource::AuctionCancelled,
                format!("AH admin cancelled #{}", removed.id),
            );
        }
        Ok(removed)
    }

    /// Фоновая очистка просроченных лотов -> доставка продавцам в `Mailbox`.
    pub fn expire_sweep(&self, server: &Server) -> usize {
        let now = unix_timestamp_secs();
        let expired: Vec<Listing> = self.listings.mutate(|data| {
            let mut out = Vec::new();
            data.listings.retain(|l| {
                if l.status == ListingStatus::Active && l.expires_at <= now {
                    out.push(l.clone());
                    false
                } else {
                    true
                }
            });
            out
        });
        if expired.is_empty() {
            return 0;
        }
        let _ = self.listings.flush();
        let prefix = self.app.prefix();
        for l in &expired {
            let _ = self.mailbox.deliver_item(
                l.seller,
                l.item.clone(),
                MailSource::AuctionExpired,
                format!("AH expired #{}", l.id),
            );
            if let Some(p) = server.get_player_by_uuid(l.seller.to_wit()) {
                let loc = self.app.player_langs.resolve_for_player(&p);
                let msg = self
                    .app
                    .i18n
                    .tr(&loc, "ah.notify.expired", &[("item", &l.item_label)]);
                prefix.send(&p, &msg);
            }
        }
        expired.len()
    }

    #[must_use]
    pub fn query(
        &self,
        category: ListingCategory,
        sort: ListingSort,
        search: Option<&str>,
        only_seller: Option<ExaUuid>,
    ) -> Vec<Listing> {
        let now = unix_timestamp_secs();
        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let mut list: Vec<Listing> = self.listings.read(|d| {
            d.listings
                .iter()
                .filter(|l| l.status == ListingStatus::Active && l.expires_at > now)
                .filter(|l| only_seller.is_none_or(|s| l.seller == s))
                .filter(|l| category == ListingCategory::All || l.category == category)
                .filter(|l| {
                    needle.as_ref().is_none_or(|q| {
                        l.item_key.to_lowercase().contains(q)
                            || l.item_label.to_lowercase().contains(q)
                            || l.seller_name.to_lowercase().contains(q)
                    })
                })
                .cloned()
                .collect()
        });

        match sort {
            ListingSort::Newest => list.sort_by_key(|a| std::cmp::Reverse(a.created_at)),
            ListingSort::PriceAsc => list.sort_by_key(|a| a.price),
            ListingSort::PriceDesc => list.sort_by_key(|a| std::cmp::Reverse(a.price)),
            ListingSort::EndingSoon => list.sort_by_key(|a| a.expires_at),
        }
        list
    }

    /// Возвращает один активный непросроченный лот по `listing_id` без клонирования всего списка.
    #[must_use]
    pub fn get_listing(&self, listing_id: u64) -> Option<Listing> {
        let now = unix_timestamp_secs();
        self.listings.read(|d| {
            d.listings
                .iter()
                .find(|l| {
                    l.id == listing_id && l.status == ListingStatus::Active && l.expires_at > now
                })
                .cloned()
        })
    }

    #[must_use]
    pub fn recent_history(&self, limit: usize) -> Vec<HistoryRecord> {
        self.history
            .read(|h| h.records.iter().rev().take(limit).cloned().collect())
    }

    /// Вычисляет рыночную статистику цен (за 1 шт.) по истории завершённых сделок аукциона.
    #[must_use]
    pub fn price_stats(&self, item_key: &str) -> Option<PriceStats> {
        let norm = normalize_item_key(item_key);
        if norm.is_empty() {
            return None;
        }
        self.history.read(|h| compute_price_stats(&h.records, &norm))
    }

    /// Возвращает активные ID лотов `(id, label)` для автодополнения `/ah cancel`.
    #[must_use]
    pub fn active_listing_ids(&self, only_seller: Option<ExaUuid>, limit: usize) -> Vec<(u64, String)> {
        let now = unix_timestamp_secs();
        self.listings.read(|d| {
            d.listings
                .iter()
                .rev()
                .filter(|l| l.status == ListingStatus::Active && l.expires_at > now)
                .filter(|l| only_seller.is_none_or(|s| l.seller == s))
                .take(limit)
                .map(|l| (l.id, l.item_label.clone()))
                .collect()
        })
    }

    /// Возвращает ключи предметов из активных лотов и истории сделок (для автодополнения).
    #[must_use]
    pub fn known_item_keys(&self) -> Vec<String> {
        let now = unix_timestamp_secs();
        let mut keys: Vec<String> = self.listings.read(|d| {
            d.listings
                .iter()
                .filter(|l| l.status == ListingStatus::Active && l.expires_at > now)
                .map(|l| l.item_key.clone())
                .collect()
        });
        self.history.read(|h| {
            for r in &h.records {
                keys.push(r.item_key.clone());
            }
        });
        keys
    }

    // =========================================================================
    // Watchlist (уведомления о выгодных лотах)
    // =========================================================================

    /// Добавляет или обновляет отслеживание цены предмета за 1 шт. Возвращает `(item_key, updated_existing)`.
    pub fn add_watch(
        &self,
        player: ExaUuid,
        raw_item: &str,
        max_unit_price: Money,
    ) -> Result<(String, bool), MarketError> {
        let item_key = normalize_item_key(raw_item);
        if item_key.is_empty() || item_key == "minecraft:air" {
            return Err(MarketError::InvalidItem);
        }
        if !max_unit_price.is_positive() {
            return Err(MarketError::InvalidPrice {
                min: Money::from_minor(1),
                max: self.app.config.read(|c| c.ledger.currency.max_money()),
            });
        }
        let max_limit = self.app.config.read(|c| c.auction.max_watchlist.max(1));
        let updated = self.watchlist.mutate(|w| {
            let list = w.by_player.entry(player).or_default();
            if let Some(existing) = list.iter_mut().find(|e| e.item_key == item_key) {
                existing.max_unit_price = max_unit_price;
                return Ok(true);
            }
            if list.len() >= max_limit {
                return Err(MarketError::LimitReached { limit: max_limit });
            }
            list.push(WatchEntry {
                item_key: item_key.clone(),
                max_unit_price,
            });
            Ok(false)
        })?;
        let _ = self.watchlist.flush();
        Ok((item_key, updated))
    }

    pub fn remove_watch(&self, player: ExaUuid, raw_item: &str) -> bool {
        let item_key = normalize_item_key(raw_item);
        if item_key.is_empty() {
            return false;
        }
        let removed = self.watchlist.mutate_if(|w| {
            let Some(list) = w.by_player.get_mut(&player) else {
                return (false, false);
            };
            let before = list.len();
            list.retain(|e| e.item_key != item_key);
            let changed = list.len() != before;
            if list.is_empty() {
                w.by_player.remove(&player);
            }
            (changed, changed)
        });
        if removed {
            let _ = self.watchlist.flush();
        }
        removed
    }

    #[must_use]
    pub fn list_watches(&self, player: ExaUuid) -> Vec<WatchEntry> {
        self.watchlist
            .read(|w| w.by_player.get(&player).cloned().unwrap_or_default())
    }

    /// Оповещает онлайн-игроков из watchlist, если выставлен лот по цене за шт. <= их лимита.
    pub fn notify_watchers(&self, server: &Server, listing: &Listing) {
        let qty = i128::from(listing.item.count().max(1));
        let unit_minor = (i128::from(listing.price.minor()) / qty).max(1);
        let matches: Vec<ExaUuid> = self.watchlist.read(|w| {
            w.by_player
                .iter()
                .filter(|&(&uid, entries)| {
                    uid != listing.seller
                        && entries.iter().any(|e| {
                            e.item_key == listing.item_key
                                && i128::from(e.max_unit_price.minor()) >= unit_minor
                        })
                })
                .map(|(&uid, _)| uid)
                .collect()
        });
        if matches.is_empty() {
            return;
        }

        let unit_money = Money::from_minor(unit_minor.min(i128::from(i64::MAX)) as i64);
        let unit_s = self.ledger.format_money(unit_money);
        let total_s = self.ledger.format_money(listing.price);
        let qty_s = listing.item.count().to_string();
        let short = short_item_key(&listing.item_key);
        let search_cmd = format!("/ah search {short}");
        let prefix = self.app.prefix();

        for uid in matches {
            let Some(p) = server.get_player_by_uuid(uid.to_wit()) else {
                continue;
            };
            let loc = self.app.player_langs.resolve_for_player(&p);
            let text = self.app.i18n.tr(
                &loc,
                "ah.watch.alert",
                &[
                    ("item", short),
                    ("qty", &qty_s),
                    ("price", &total_s),
                    ("unit", &unit_s),
                ],
            );
            let btn = self.app.i18n.tr(&loc, "ah.watch.alert_btn", &[]);
            let comp = prefix
                .legacy(&text)
                .add_child(legacy(" "))
                .add_child(clickable_command(&btn, &search_cmd, false, None));
            p.send_system_message(comp, false);
        }
    }

    /// Метрики аукциона за последние 24 часа для `/eco metrics`.
    #[must_use]
    pub fn metrics_24h(&self) -> MarketMetrics24h {
        let now = unix_timestamp_secs();
        let cutoff = now.saturating_sub(86_400);
        let active_listings = self.listings.read(|d| {
            d.listings
                .iter()
                .filter(|l| l.status == ListingStatus::Active && l.expires_at > now)
                .count()
        });

        let (sales_24h, volume_24h, top_items_24h) = self.history.read(|h| {
            let mut sales = 0usize;
            let mut vol = Money::ZERO;
            let mut by_item: HashMap<String, (Money, u32)> = HashMap::new();
            for r in &h.records {
                if r.ts < cutoff {
                    continue;
                }
                sales += 1;
                vol = vol.saturating_add(r.total_price);
                let entry = by_item
                    .entry(r.item_key.clone())
                    .or_insert((Money::ZERO, 0));
                entry.0 = entry.0.saturating_add(r.total_price);
                entry.1 = entry.1.saturating_add(r.qty);
            }
            let mut items: Vec<(String, Money, u32)> = by_item
                .into_iter()
                .map(|(k, (v, q))| (k, v, q))
                .collect();
            items.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
            items.truncate(3);
            (sales, vol, items)
        });

        MarketMetrics24h {
            active_listings,
            sales_24h,
            volume_24h,
            top_items_24h,
        }
    }
}

fn compute_price_stats(records: &[HistoryRecord], norm_key: &str) -> Option<PriceStats> {
    let mut sales_count = 0usize;
    let mut total_qty: u128 = 0;
    let mut total_minor: i128 = 0;
    let mut min_unit: i64 = i64::MAX;
    let mut max_unit: i64 = 0;
    let mut last_unit: i64 = 0;

    for r in records {
        if r.item_key != norm_key || r.qty == 0 || !r.total_price.is_positive() {
            continue;
        }
        let qty = i128::from(r.qty);
        let total = i128::from(r.total_price.minor());
        let unit = (total / qty).clamp(1, i128::from(i64::MAX)) as i64;
        sales_count += 1;
        total_qty = total_qty.saturating_add(u128::from(r.qty));
        total_minor = total_minor.saturating_add(total);
        min_unit = min_unit.min(unit);
        max_unit = max_unit.max(unit);
        last_unit = unit;
    }

    if sales_count == 0 || total_qty == 0 {
        return None;
    }
    let avg_unit = (total_minor / (total_qty as i128)).clamp(1, i128::from(i64::MAX)) as i64;
    Some(PriceStats {
        sales_count,
        avg_unit_price: Money::from_minor(avg_unit),
        min_unit_price: Money::from_minor(min_unit),
        max_unit_price: Money::from_minor(max_unit),
        last_unit_price: Money::from_minor(last_unit),
    })
}

struct OrderFillGuard<'a> {
    in_flight: &'a Mutex<HashMap<u64, u32>>,
    order_id: u64,
}

impl Drop for OrderFillGuard<'_> {
    fn drop(&mut self) {
        let mut map = self.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cnt) = map.get_mut(&self.order_id) {
            if *cnt <= 1 {
                map.remove(&self.order_id);
            } else {
                *cnt -= 1;
            }
        }
    }
}

/// Биржа заказов на скупку (`/orders` / вкладка Buy Orders в `/ah`) с Escrow и строгой `VanillaStrict` проверкой.
pub struct OrderService {
    app: Arc<ExaApp<EconomyConfig>>,
    ledger: Arc<EconomyLedger>,
    mailbox: Arc<MailboxService>,
    offline: Arc<OfflineSummaryStore>,
    orders: Arc<DirtyStore<OrdersData>>,
    /// Счётчик активных `fill_order` по `order_id`.
    /// Порядок блокировок: `in_flight_fills` ВСЕГДА берётся до `orders`.
    in_flight_fills: Mutex<HashMap<u64, u32>>,
    next_id: AtomicU64,
}

impl OrderService {
    #[must_use]
    pub fn open(
        app: Arc<ExaApp<EconomyConfig>>,
        ledger: Arc<EconomyLedger>,
        mailbox: Arc<MailboxService>,
        offline: Arc<OfflineSummaryStore>,
    ) -> Arc<Self> {
        let orders = DirtyStore::<OrdersData>::load(
            Arc::clone(&app.fs),
            "market/orders.bin",
            StorageFormat::Binary,
        );
        let max_existing = orders.read(|d| d.orders.iter().map(|o| o.id).max().unwrap_or(0));
        let seed = max_existing.saturating_add(1).max(1);

        Arc::new(Self {
            app,
            ledger,
            mailbox,
            offline,
            orders,
            in_flight_fills: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(seed),
        })
    }

    pub fn register_autosave(&self, app: &ExaApp<EconomyConfig>) {
        app.track_dirty(&self.orders, Some(20 * 30));
    }

    async fn resolve_limit(&self, player: &Player) -> usize {
        let (default_limit, mut tiers) = self
            .app
            .config
            .read(|c| (c.buy_orders.default_limit, c.buy_orders.limit_tiers.clone()));
        tiers.sort_unstable();
        tiers.reverse();
        let mut best = default_limit;
        for tier in tiers {
            if tier <= best {
                break;
            }
            let node = self.app.perms.node(&format!("orders.limit.{tier}"));
            if player.has_permission(node).await {
                best = tier;
                break;
            }
        }
        best
    }

    pub fn count_by_buyer(&self, buyer: ExaUuid) -> usize {
        let now = unix_timestamp_secs();
        self.orders.read(|d| {
            d.orders
                .iter()
                .filter(|o| o.buyer == buyer && o.remaining_qty > 0 && o.expires_at > now)
                .count()
        })
    }

    /// Создаёт заказ на скупку: списывает `qty * unit_price + creation_fee` в Escrow до записи ордера.
    pub async fn create_order(
        &self,
        player: &Player,
        raw_item: &str,
        qty: u32,
        unit_price: Money,
    ) -> Result<(BuyOrder, Money), MarketError> {
        let item_key = normalize_item_key(raw_item);
        if item_key.is_empty() || item_key == "minecraft:air" {
            return Err(MarketError::InvalidItem);
        }

        let (min_p, max_p, max_qty, def_h, fee_pct, blacklist) = self.app.config.read(|c| {
            let cur = &c.ledger.currency;
            (
                cur.parse_amount(&c.buy_orders.min_unit_price)
                    .unwrap_or(Money::from_minor(1)),
                cur.parse_amount(&c.buy_orders.max_unit_price)
                    .unwrap_or(Money::from_minor(1_000_000_000)),
                c.buy_orders.max_qty_per_order.max(1),
                c.buy_orders.default_duration_hours.max(1),
                c.buy_orders.creation_fee_percent,
                c.buy_orders.blacklisted_items.clone(),
            )
        });

        if matches_item_patterns(&item_key, &blacklist) || is_shulker_box_key(&item_key) {
            return Err(MarketError::BlacklistedItem);
        }
        if qty == 0 || qty > max_qty {
            return Err(MarketError::InvalidQuantity { max: max_qty });
        }
        if unit_price < min_p || unit_price > max_p || !unit_price.is_positive() {
            return Err(MarketError::InvalidPrice {
                min: min_p,
                max: max_p,
            });
        }

        let buyer_uuid = ExaUuid::from_wit(player.get_id());
        let limit = self.resolve_limit(player).await;
        if self.count_by_buyer(buyer_uuid) >= limit {
            return Err(MarketError::LimitReached { limit });
        }

        let escrow = unit_price
            .checked_mul(i64::from(qty))
            .ok_or(MarketError::InvalidPrice {
                min: min_p,
                max: max_p,
            })?;
        let tax_exempt = player
            .has_permission(self.app.perms.node("tax.exempt"))
            .await;
        let creation_fee = if tax_exempt {
            Money::ZERO
        } else {
            escrow
                .checked_bps_ceil(percent_to_bps(fee_pct))
                .unwrap_or(Money::ZERO)
        };
        let total_charge = escrow
            .checked_add(creation_fee)
            .ok_or(MarketError::InvalidPrice {
                min: min_p,
                max: max_p,
            })?;

        self.ledger
            .withdraw(
                buyer_uuid,
                total_charge,
                format!("buy order escrow ({qty}x {item_key})"),
                None,
            )
            .await
            .map_err(MarketError::Ledger)?;
        if creation_fee.is_positive() {
            self.ledger.collect_tax("orders", creation_fee);
        }

        let now = unix_timestamp_secs();
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let order = BuyOrder {
            id,
            buyer: buyer_uuid,
            buyer_name: player.get_name(),
            item_key,
            total_qty: qty,
            remaining_qty: qty,
            unit_price,
            escrow_remaining: escrow,
            created_at: now,
            expires_at: now.saturating_add(def_h.saturating_mul(3600)),
        };

        self.orders.mutate(|d| d.orders.push(order.clone()));
        let _ = self.orders.flush();
        Ok((order, creation_fee))
    }

    /// Частично или полностью исполняет заказ `order_id` строго ванильными предметами из инвентаря продавца.
    pub async fn fill_order(
        &self,
        server: &Server,
        seller: &Player,
        order_id: u64,
        requested_qty: u32,
    ) -> Result<OrderFillOutcome, MarketError> {
        if requested_qty == 0 {
            return Err(MarketError::InvalidQuantity { max: 2304 });
        }
        let seller_uuid = ExaUuid::from_wit(seller.get_id());
        let seller_name = seller.get_name();
        let now = unix_timestamp_secs();

        // 1. Регистрируем активное исполнение (блокирует cancel_order и expire_sweep) и резервируем qty.
        let fill_guard = {
            let mut in_flight = self
                .in_flight_fills
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *in_flight.entry(order_id).or_insert(0) += 1;
            OrderFillGuard {
                in_flight: &self.in_flight_fills,
                order_id,
            }
        };

        let (buyer_uuid, item_key, unit_price, reserved) = self.orders.mutate(|data| {
            let Some(o) = data.orders.iter_mut().find(|o| o.id == order_id) else {
                return Err(MarketError::NotFound);
            };
            if o.remaining_qty == 0 || o.expires_at <= now {
                return Err(MarketError::AlreadySold);
            }
            if o.buyer == seller_uuid {
                return Err(MarketError::OwnDeal);
            }
            let take = requested_qty.min(o.remaining_qty);
            o.remaining_qty -= take;
            Ok((o.buyer, o.item_key.clone(), o.unit_price, take))
        })?;

        // 2. Изымаем строго ванильные (без износа/зачарований/NBT) предметы из инвентаря продавца
        let pinv = seller.get_inventory();
        let actual_taken = match take_vanilla_items(&pinv, &item_key, reserved).await {
            Ok(n) => n,
            Err(err) => {
                // Возвращаем резерв в ордер
                self.orders.mutate(|data| {
                    if let Some(o) = data.orders.iter_mut().find(|o| o.id == order_id) {
                        o.remaining_qty = o.remaining_qty.saturating_add(reserved);
                    }
                });
                return Err(MarketError::Storage(err.to_string()));
            }
        };

        let unfulfilled = reserved.saturating_sub(actual_taken);
        if actual_taken == 0 {
            self.orders.mutate(|data| {
                if let Some(o) = data.orders.iter_mut().find(|o| o.id == order_id) {
                    o.remaining_qty = o.remaining_qty.saturating_add(reserved);
                }
            });
            return Err(MarketError::NoMatchingVanillaItems);
        }

        // 3. Корректируем ордер: возвращаем `unfulfilled` и списываем `gross` из Escrow.
        // Удаляем ордер только если `remaining_qty == 0` и мы последний in-flight продавец по нему.
        let gross = unit_price
            .checked_mul(i64::from(actual_taken))
            .unwrap_or(Money::ZERO);
        let remaining_after = {
            let in_flight = self
                .in_flight_fills
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let is_last_in_flight = in_flight.get(&order_id).copied().unwrap_or(1) <= 1;
            self.orders.mutate(|data| {
                let mut rem_after = 0u32;
                if let Some(pos) = data.orders.iter().position(|o| o.id == order_id) {
                    let o = &mut data.orders[pos];
                    o.remaining_qty = o.remaining_qty.saturating_add(unfulfilled);
                    o.escrow_remaining = o.escrow_remaining.saturating_sub(gross);
                    rem_after = o.remaining_qty;
                    if o.remaining_qty == 0 && is_last_in_flight {
                        data.orders.remove(pos);
                    }
                }
                rem_after
            })
        };
        let _ = self.orders.flush();
        drop(fill_guard);

        // 4. Выплачиваем продавцу (с учётом налога и `tax.exempt`)
        let sales_tax_pct = self.app.config.read(|c| c.buy_orders.sales_tax_percent);
        let seller_exempt = seller
            .has_permission(self.app.perms.node("tax.exempt"))
            .await;
        let fee_bps = if seller_exempt {
            0
        } else {
            percent_to_bps(sales_tax_pct)
        };
        let (net, tax) = gross
            .checked_split_fee(fee_bps)
            .unwrap_or((gross, Money::ZERO));
        if tax.is_positive() {
            self.ledger.collect_tax("orders", tax);
        }

        let currency_id = self.app.config.read(|c| c.ledger.currency.id.clone());
        if net.is_positive()
            && let Err(err) = self
                .ledger
                .deposit(
                    seller_uuid,
                    net,
                    format!("order fill #{order_id} ({actual_taken}x {item_key})"),
                    None,
                )
                .await
        {
            tracing::warn!(
                plugin = "ExaEconomy",
                order_id,
                seller = %seller_uuid,
                error = %err,
                "seller deposit failed on order fill; routing payout to mailbox"
            );
            let _ = self.mailbox.deliver_currency(
                seller_uuid,
                net,
                currency_id,
                MailSource::FailedRefund,
                format!("order fill #{order_id}"),
            );
        }

        // 5. Доставляем купленные ванильные стаки покупателю в Mailbox (порциями по 64)
        let mut left = actual_taken;
        while left > 0 {
            let chunk = left.min(64) as u8;
            left -= u32::from(chunk);
            let stack = ItemStack::of(&item_key, chunk);
            let snap = match ItemSnapshot::from_stack(&stack).await {
                Ok(Some(s)) => s,
                _ => build_vanilla_snapshot(&item_key, chunk),
            };
            let _ = self.mailbox.deliver_item(
                buyer_uuid,
                snap,
                MailSource::OrderFill,
                format!("order #{order_id} by {seller_name}"),
            );
        }

        // 6. Уведомляем покупателя, если он онлайн, иначе пишем в оффлайн-сводку
        if let Some(buyer_p) = server.get_player_by_uuid(buyer_uuid.to_wit()) {
            let loc = self.app.player_langs.resolve_for_player(&buyer_p);
            let qty_s = actual_taken.to_string();
            let msg = self.app.i18n.tr(
                &loc,
                "orders.notify.filled",
                &[
                    ("qty", &qty_s),
                    ("item", short_item_key(&item_key)),
                    ("seller", &seller_name),
                ],
            );
            self.app.prefix().send(&buyer_p, &msg);
        } else {
            self.offline.record_order_fill(buyer_uuid, actual_taken);
        }

        Ok(OrderFillOutcome {
            order_id,
            item_key,
            filled_qty: actual_taken,
            remaining_qty: remaining_after,
            gross,
            net,
            tax,
        })
    }

    pub async fn cancel_order(
        &self,
        player: &Player,
        order_id: u64,
        is_admin: bool,
    ) -> Result<(BuyOrder, Money), MarketError> {
        let actor = ExaUuid::from_wit(player.get_id());
        // Строгий порядок блокировок: in_flight_fills -> orders.
        // Запрещаем отмену заказа, пока по нему идёт активное исполнение (анти-дюп эскроу).
        let removed = {
            let in_flight = self
                .in_flight_fills
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if in_flight.contains_key(&order_id) {
                return Err(MarketError::Ledger(LedgerError::Busy));
            }
            self.orders.mutate(|data| {
                let Some(pos) = data.orders.iter().position(|o| o.id == order_id) else {
                    return Err(MarketError::NotFound);
                };
                if !is_admin && data.orders[pos].buyer != actor {
                    return Err(MarketError::NotOwner);
                }
                Ok(data.orders.remove(pos))
            })?
        };
        let _ = self.orders.flush();

        let refund = removed.escrow_remaining;
        if refund.is_positive() {
            let cur = self.app.config.read(|c| c.ledger.currency.id.clone());
            if let Err(err) = self
                .ledger
                .deposit(
                    removed.buyer,
                    refund,
                    format!("order cancelled #{order_id} escrow refund"),
                    None,
                )
                .await
            {
                tracing::warn!(
                    plugin = "ExaEconomy",
                    order_id,
                    error = %err,
                    "order cancel refund deposit failed; routing to mailbox"
                );
                let _ = self.mailbox.deliver_currency(
                    removed.buyer,
                    refund,
                    cur,
                    MailSource::OrderRefund,
                    format!("order #{order_id} refund"),
                );
            }
        }
        Ok((removed, refund))
    }

    /// Фоновая очистка просроченных заказов с возвратом неиспользованного Escrow покупателю.
    pub async fn expire_sweep(&self, server: &Server) -> usize {
        let now = unix_timestamp_secs();
        let expired: Vec<BuyOrder> = {
            let in_flight = self
                .in_flight_fills
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.orders.mutate(|data| {
                let mut out = Vec::new();
                data.orders.retain(|o| {
                    if !in_flight.contains_key(&o.id)
                        && (o.remaining_qty == 0 || o.expires_at <= now)
                    {
                        out.push(o.clone());
                        false
                    } else {
                        true
                    }
                });
                out
            })
        };
        if expired.is_empty() {
            return 0;
        }
        let _ = self.orders.flush();

        let cur = self.app.config.read(|c| c.ledger.currency.id.clone());
        let prefix = self.app.prefix();
        for o in &expired {
            if o.escrow_remaining.is_positive()
                && self
                    .ledger
                    .deposit(
                        o.buyer,
                        o.escrow_remaining,
                        format!("order expired #{} escrow refund", o.id),
                        None,
                    )
                    .await
                    .is_err()
            {
                let _ = self.mailbox.deliver_currency(
                    o.buyer,
                    o.escrow_remaining,
                    cur.clone(),
                    MailSource::OrderRefund,
                    format!("order #{} expired", o.id),
                );
            }
            if let Some(p) = server.get_player_by_uuid(o.buyer.to_wit()) {
                let loc = self.app.player_langs.resolve_for_player(&p);
                let refund_s = self.ledger.format_money(o.escrow_remaining);
                let msg = self.app.i18n.tr(
                    &loc,
                    "orders.notify.expired",
                    &[
                        ("item", short_item_key(&o.item_key)),
                        ("amount", &refund_s),
                    ],
                );
                prefix.send(&p, &msg);
            }
        }
        expired.len()
    }

    /// Возвращает активные ордера (по умолчанию отсортированы по лучшей цене за штуку — выше сначала).
    #[must_use]
    pub fn query(&self, search: Option<&str>, only_buyer: Option<ExaUuid>) -> Vec<BuyOrder> {
        let now = unix_timestamp_secs();
        let needle = search
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);

        let mut list: Vec<BuyOrder> = self.orders.read(|d| {
            d.orders
                .iter()
                .filter(|o| o.remaining_qty > 0 && o.expires_at > now)
                .filter(|o| only_buyer.is_none_or(|b| o.buyer == b))
                .filter(|o| {
                    needle.as_ref().is_none_or(|q| {
                        o.item_key.to_lowercase().contains(q)
                            || o.buyer_name.to_lowercase().contains(q)
                    })
                })
                .cloned()
                .collect()
        });

        list.sort_by(|a, b| {
            b.unit_price
                .cmp(&a.unit_price)
                .then_with(|| a.created_at.cmp(&b.created_at))
        });
        list
    }

    /// Возвращает активные ID заказов `(id, short_item_key)` для автодополнения `/orders fill` и `/orders cancel`.
    #[must_use]
    pub fn active_order_ids(
        &self,
        only_buyer: Option<ExaUuid>,
        exclude_buyer: Option<ExaUuid>,
        limit: usize,
    ) -> Vec<(u64, String)> {
        let now = unix_timestamp_secs();
        self.orders.read(|d| {
            d.orders
                .iter()
                .rev()
                .filter(|o| o.remaining_qty > 0 && o.expires_at > now)
                .filter(|o| only_buyer.is_none_or(|b| o.buyer == b))
                .filter(|o| exclude_buyer.is_none_or(|b| o.buyer != b))
                .take(limit)
                .map(|o| (o.id, short_item_key(&o.item_key).to_owned()))
                .collect()
        })
    }

    /// Возвращает `(active_orders_count, total_locked_escrow)` для `/eco metrics`.
    #[must_use]
    pub fn metrics(&self) -> (usize, Money) {
        let now = unix_timestamp_secs();
        self.orders.read(|d| {
            let mut count = 0usize;
            let mut escrow = Money::ZERO;
            for o in &d.orders {
                if o.remaining_qty > 0 && o.expires_at > now {
                    count += 1;
                    escrow = escrow.saturating_add(o.escrow_remaining);
                }
            }
            (count, escrow)
        })
    }
}

/// Строит чистый ванильный `ItemSnapshot` без вызова хоста (fallback и юнит-тесты).
#[must_use]
pub fn build_vanilla_snapshot(item_key: &str, count: u8) -> ItemSnapshot {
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
                SerializableNbtTag::StringTag(normalize_item_key(item_key)),
                SerializableNbtTag::Int(i32::from(count.max(1))),
            ],
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_classification_covers_core_groups() {
        assert_eq!(
            ListingCategory::classify("minecraft:diamond_sword"),
            ListingCategory::Combat
        );
        assert_eq!(
            ListingCategory::classify("minecraft:netherite_pickaxe"),
            ListingCategory::Tools
        );
        assert_eq!(
            ListingCategory::classify("minecraft:diamond"),
            ListingCategory::Resources
        );
        assert_eq!(
            ListingCategory::classify("minecraft:golden_carrot"),
            ListingCategory::Food
        );
        assert_eq!(
            ListingCategory::classify("minecraft:oak_planks"),
            ListingCategory::Blocks
        );
        assert_eq!(
            ListingCategory::classify("minecraft:ender_pearl"),
            ListingCategory::Misc
        );
    }

    #[test]
    fn vanilla_snapshot_helper_is_valid_unmodified() {
        let snap = build_vanilla_snapshot("DIAMOND", 32);
        assert_eq!(snap.normalized_item_id().as_deref(), Some("minecraft:diamond"));
        assert_eq!(snap.count(), 32);
        assert!(snap.is_vanilla_unmodified());
    }

    #[test]
    fn order_escrow_math_preserves_exact_minor_units() {
        let unit = Money::from_minor(250); // $2.50
        let qty = 64u32;
        let escrow = unit.checked_mul(i64::from(qty)).unwrap();
        assert_eq!(escrow, Money::from_minor(16_000));

        // Частичное исполнение 20 шт -> 44 шт остаётся, остаток escrow = 44 * 250 = 11_000
        let fill_gross = unit.checked_mul(20).unwrap();
        let rem_escrow = escrow.saturating_sub(fill_gross);
        assert_eq!(rem_escrow, Money::from_minor(11_000));
        assert_eq!(rem_escrow, unit.checked_mul(44).unwrap());
    }

    #[test]
    fn price_stats_computes_weighted_average_and_bounds() {
        let mk = |item: &str, qty: u32, total_minor: i64| HistoryRecord {
            ts: 1,
            kind: "auction".to_owned(),
            seller: ExaUuid(1),
            seller_name: "a".to_owned(),
            buyer: ExaUuid(2),
            buyer_name: "b".to_owned(),
            item_key: item.to_owned(),
            qty,
            total_price: Money::from_minor(total_minor),
            fee: Money::ZERO,
        };
        let recs = vec![
            mk("minecraft:diamond", 10, 10_000), // 1000/ea
            mk("minecraft:iron_ingot", 64, 6_400),
            mk("minecraft:diamond", 10, 20_000), // 2000/ea
            mk("minecraft:diamond", 2, 1_000),   // 500/ea
        ];
        let st = compute_price_stats(&recs, "minecraft:diamond").unwrap();
        assert_eq!(st.sales_count, 3);
        assert_eq!(st.min_unit_price, Money::from_minor(500));
        assert_eq!(st.max_unit_price, Money::from_minor(2_000));
        assert_eq!(st.last_unit_price, Money::from_minor(500));
        // (10_000 + 20_000 + 1_000) / (10 + 10 + 2) = 31_000 / 22 = 1409
        assert_eq!(st.avg_unit_price, Money::from_minor(1409));
        assert!(compute_price_stats(&recs, "minecraft:emerald").is_none());
    }
}
