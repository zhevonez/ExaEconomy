use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use exa_core::prelude::*;
use pumpkin_plugin_api::common::{ClickType, NbtTree};
use pumpkin_plugin_api::player::Player;
use pumpkin_plugin_api::{ItemStack, Screen, Server, TextComponent};

use crate::config::EconomyConfig;
use crate::item_util::short_item_key;
use crate::ledger::EconomyLedger;
use crate::mailbox::{ClaimOutcome, MailEntry, MailPayload, MailboxService};
use crate::market::{
    AuctionService, BuyOrder, Listing, ListingCategory, ListingSort, MarketError, OrderService,
};

const CONTENT_START: u32 = 9;
const CONTENT_END: u32 = 45;
const PER_PAGE: usize = 36;

const TAB_LISTINGS: u32 = 1;
const TAB_ORDERS: u32 = 3;
const TAB_MY_DEALS: u32 = 5;
const TAB_MAILBOX: u32 = 7;

const BTN_PREV: u32 = 45;
const BTN_CATEGORY_OR_CLAIM_ALL: u32 = 46;
const BTN_SORT: u32 = 47;
const BTN_SEARCH: u32 = 48;
const BTN_INFO: u32 = 49;
const BTN_REFRESH: u32 = 50;
const BTN_NEXT: u32 = 53;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarketTab {
    Listings,
    Orders,
    MyDeals,
    Mailbox,
}

#[derive(Debug, Clone)]
enum RenderedSlotAction {
    Listing(u64),
    Order(u64),
    CancelListing(u64),
    CancelOrder(u64),
    ClaimMail(u64),
}

struct MarketViewState {
    tab: MarketTab,
    category: ListingCategory,
    sort: ListingSort,
    search: Option<String>,
    total_pages: usize,
    slot_actions: Vec<Option<RenderedSlotAction>>,
}

/// Единый 6×9 GUI маркетплейса (`/ah` и `/orders`):
/// вкладки Аукцион (Buy-Now), Заказы на скупку, Мои сделки и Почта (`Mailbox`).
pub struct MarketGuiScreen {
    app: Arc<ExaApp<EconomyConfig>>,
    ledger: Arc<EconomyLedger>,
    mailbox: Arc<MailboxService>,
    auction: Arc<AuctionService>,
    orders: Arc<OrderService>,
    viewer: ExaUuid,
    locale: String,
    page: AtomicUsize,
    view: Mutex<MarketViewState>,
}

impl MarketGuiScreen {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        app: Arc<ExaApp<EconomyConfig>>,
        ledger: Arc<EconomyLedger>,
        mailbox: Arc<MailboxService>,
        auction: Arc<AuctionService>,
        orders: Arc<OrderService>,
        viewer: ExaUuid,
        locale: String,
        initial_tab: MarketTab,
        initial_search: Option<String>,
    ) -> Self {
        Self {
            app,
            ledger,
            mailbox,
            auction,
            orders,
            viewer,
            locale,
            page: AtomicUsize::new(0),
            view: Mutex::new(MarketViewState {
                tab: initial_tab,
                category: ListingCategory::All,
                sort: ListingSort::Newest,
                search: initial_search,
                total_pages: 1,
                slot_actions: vec![None; PER_PAGE],
            }),
        }
    }

    fn clone_for_reopen(&self) -> Self {
        let (tab, cat, sort, search) = {
            let v = self.view.lock().unwrap_or_else(PoisonError::into_inner);
            (v.tab, v.category, v.sort, v.search.clone())
        };
        let s = Self::new(
            Arc::clone(&self.app),
            Arc::clone(&self.ledger),
            Arc::clone(&self.mailbox),
            Arc::clone(&self.auction),
            Arc::clone(&self.orders),
            self.viewer,
            self.locale.clone(),
            tab,
            search,
        );
        s.page.store(self.page.load(Ordering::Relaxed), Ordering::Relaxed);
        {
            let mut v = s.view.lock().unwrap_or_else(PoisonError::into_inner);
            v.category = cat;
            v.sort = sort;
        }
        s
    }

    fn format_remaining(&self, expires_at: u64) -> String {
        let now = unix_timestamp_secs();
        let rem = expires_at.saturating_sub(now);
        format_duration_compact(Duration::from_secs(rem))
    }

    async fn render_listing_slot(&self, l: &Listing) -> GuiSlot {
        let i18n = &self.app.i18n;
        let price_s = self.ledger.format_money(l.price);
        let time_s = self.format_remaining(l.expires_at);
        let id_s = l.id.to_string();

        let mut lore = vec![
            i18n.tr(&self.locale, "market.lore.id", &[("id", &id_s)]),
            i18n.tr(&self.locale, "market.lore.seller", &[("player", &l.seller_name)]),
            i18n.tr(&self.locale, "market.lore.price", &[("price", &price_s)]),
        ];
        if let Some(stats) = self.auction.price_stats(&l.item_key) {
            let avg_s = self.ledger.format_money(stats.avg_unit_price);
            let cnt_s = stats.sales_count.to_string();
            lore.push(i18n.tr(
                &self.locale,
                "market.lore.avg_price",
                &[("price", &avg_s), ("count", &cnt_s)],
            ));
            if stats.avg_unit_price.is_positive() {
                let qty = i128::from(l.item.count().max(1));
                let unit_minor = i128::from(l.price.minor()) / qty;
                let avg_minor = i128::from(stats.avg_unit_price.minor());
                let diff_pct = ((unit_minor - avg_minor) * 100) / avg_minor;
                let badge = if diff_pct <= -5 {
                    let pct = (-diff_pct).to_string();
                    i18n.tr(&self.locale, "market.lore.deal_cheap", &[("pct", &pct)])
                } else if diff_pct >= 5 {
                    let pct = diff_pct.to_string();
                    i18n.tr(&self.locale, "market.lore.deal_expensive", &[("pct", &pct)])
                } else {
                    i18n.tr(&self.locale, "market.lore.deal_fair", &[])
                };
                lore.push(badge);
            }
        }
        lore.push(i18n.tr(&self.locale, "market.lore.expires", &[("time", &time_s)]));
        lore.push("".to_owned());
        lore.push(i18n.tr(&self.locale, "market.lore.lmb_buy", &[]));
        if is_shulker_box_key(&l.item_key) {
            lore.push(i18n.tr(&self.locale, "market.lore.rmb_shulker", &[]));
        }

        if let Some(stack) = l.item.to_stack() {
            let comps: Vec<TextComponent> = lore
                .iter()
                .map(|line| legacy_no_italic(line))
                .collect();
            stack.set_lore(comps).await;
            GuiSlot::Raw(stack)
        } else {
            GuiSlot::Spec(
                GuiItemSpec::new(&l.item_key, l.item.count().clamp(1, 64) as u8)
                    .name(format!("&f{}", l.item_label))
                    .lore(lore),
            )
        }
    }

    fn render_order_spec(&self, o: &BuyOrder) -> GuiItemSpec {
        let i18n = &self.app.i18n;
        let unit_s = self.ledger.format_money(o.unit_price);
        let escrow_s = self.ledger.format_money(o.escrow_remaining);
        let time_s = self.format_remaining(o.expires_at);
        let id_s = o.id.to_string();
        let rem_s = o.remaining_qty.to_string();
        let tot_s = o.total_qty.to_string();
        let short = short_item_key(&o.item_key);

        GuiItemSpec::new(&o.item_key, 1)
            .name(i18n.tr(
                &self.locale,
                "orders.gui.entry_title",
                &[("item", short), ("price", &unit_s)],
            ))
            .lore([
                i18n.tr(&self.locale, "market.lore.id", &[("id", &id_s)]),
                i18n.tr(&self.locale, "orders.gui.buyer", &[("player", &o.buyer_name)]),
                i18n.tr(
                    &self.locale,
                    "orders.gui.remaining",
                    &[("remaining", &rem_s), ("total", &tot_s)],
                ),
                i18n.tr(&self.locale, "orders.gui.escrow", &[("amount", &escrow_s)]),
                i18n.tr(&self.locale, "market.lore.expires", &[("time", &time_s)]),
                "".to_owned(),
                i18n.tr(&self.locale, "orders.gui.hint_fill", &[]),
            ])
    }

    async fn render_mail_slot(&self, entry: &MailEntry) -> GuiSlot {
        let i18n = &self.app.i18n;
        let src = i18n.tr(&self.locale, entry.source.i18n_key(), &[]);
        let mut lore = vec![
            i18n.tr(&self.locale, "mail.gui.source", &[("source", &src)]),
        ];
        if !entry.note.is_empty() {
            lore.push(i18n.tr(&self.locale, "mail.gui.note", &[("note", &entry.note)]));
        }
        lore.push("".to_owned());
        lore.push(i18n.tr(&self.locale, "mail.gui.click_claim", &[]));

        match &entry.payload {
            MailPayload::Item(snap) => {
                if let Some(stack) = snap.to_stack() {
                    let comps: Vec<TextComponent> =
                        lore.iter().map(|l| legacy_no_italic(l)).collect();
                    stack.set_lore(comps).await;
                    GuiSlot::Raw(stack)
                } else {
                    GuiSlot::Spec(
                        GuiItemSpec::new("minecraft:chest", 1)
                            .name(format!("&f{}", snap.short_label()))
                            .lore(lore),
                    )
                }
            }
            MailPayload::Currency { amount, .. } => {
                let amt_s = self.ledger.format_money(*amount);
                GuiSlot::Spec(
                    GuiItemSpec::new("minecraft:gold_ingot", 1)
                        .name(i18n.tr(
                            &self.locale,
                            "mail.gui.currency_title",
                            &[("amount", &amt_s)],
                        ))
                        .lore(lore)
                        .glint(true),
                )
            }
        }
    }
}

impl GuiScreen for MarketGuiScreen {
    fn screen_type(&self) -> Screen {
        Screen::Generic9x6
    }

    fn policy(&self) -> ClickPolicy {
        ClickPolicy::ReadOnly
    }

    fn click_cooldown(&self) -> Option<Duration> {
        Some(Duration::from_millis(180))
    }

    fn title(&self, _ctx: &GuiContext<'_>) -> TextComponent {
        let tab = self.view.lock().unwrap_or_else(PoisonError::into_inner).tab;
        let key = match tab {
            MarketTab::Listings => "market.title.listings",
            MarketTab::Orders => "market.title.orders",
            MarketTab::MyDeals => "market.title.my_deals",
            MarketTab::Mailbox => "market.title.mailbox",
        };
        legacy(&self.app.i18n.tr(&self.locale, key, &[]))
    }

    async fn render(&self, _ctx: &GuiContext<'_>) -> Vec<(u32, GuiSlot)> {
        let (tab, cat, sort, search) = {
            let v = self.view.lock().unwrap_or_else(PoisonError::into_inner);
            (v.tab, v.category, v.sort, v.search.clone())
        };
        let (auction_on, orders_on) = self
            .app
            .config
            .read(|c| (c.modules.auction, c.modules.buy_orders));

        let i18n = &self.app.i18n;
        let mut canvas = GuiCanvas::new(6);
        let pane = GuiItemSpec::new("minecraft:gray_stained_glass_pane", 1).name(" ");

        // Верхняя и нижняя панели
        for s in 0..9u32 {
            canvas.set_spec(s, pane.clone());
        }
        for s in 45..54u32 {
            canvas.set_spec(s, pane.clone());
        }

        // Вкладки
        if auction_on {
            canvas.set_spec(
                TAB_LISTINGS,
                GuiItemSpec::new("minecraft:diamond", 1)
                    .name(i18n.tr(&self.locale, "market.tab.listings", &[]))
                    .glint(tab == MarketTab::Listings),
            );
        }
        if orders_on {
            canvas.set_spec(
                TAB_ORDERS,
                GuiItemSpec::new("minecraft:hopper", 1)
                    .name(i18n.tr(&self.locale, "market.tab.orders", &[]))
                    .glint(tab == MarketTab::Orders),
            );
        }
        canvas.set_spec(
            TAB_MY_DEALS,
            GuiItemSpec::new("minecraft:chest", 1)
                .name(i18n.tr(&self.locale, "market.tab.my_deals", &[]))
                .glint(tab == MarketTab::MyDeals),
        );
        let mail_cnt = self.mailbox.count(self.viewer);
        let mail_cnt_s = mail_cnt.to_string();
        canvas.set_spec(
            TAB_MAILBOX,
            GuiItemSpec::new("minecraft:ender_chest", mail_cnt.clamp(1, 64) as u8)
                .name(i18n.tr(
                    &self.locale,
                    "market.tab.mailbox",
                    &[("count", &mail_cnt_s)],
                ))
                .glint(tab == MarketTab::Mailbox || mail_cnt > 0),
        );

        // Контентная область
        let mut actions: Vec<Option<RenderedSlotAction>> = vec![None; PER_PAGE];
        let requested_page = self.page.load(Ordering::Relaxed);
        let total_items: usize;
        let pag: Pagination;

        match tab {
            MarketTab::Listings => {
                let all = self.auction.query(cat, sort, search.as_deref(), None);
                total_items = all.len();
                pag = Pagination::new(requested_page, PER_PAGE, total_items);
                self.page.store(pag.clamped_page(), Ordering::Relaxed);
                for (i, listing) in all[pag.range()].iter().enumerate() {
                    let slot_idx = CONTENT_START + i as u32;
                    canvas.set(slot_idx, self.render_listing_slot(listing).await);
                    actions[i] = Some(RenderedSlotAction::Listing(listing.id));
                }

                // Кнопки фильтрации и сортировки
                let cat_lbl = i18n.tr(&self.locale, cat.i18n_key(), &[]);
                canvas.set_spec(
                    BTN_CATEGORY_OR_CLAIM_ALL,
                    GuiItemSpec::new("minecraft:compass", 1)
                        .name(i18n.tr(
                            &self.locale,
                            "market.btn.category",
                            &[("category", &cat_lbl)],
                        ))
                        .add_lore(i18n.tr(&self.locale, "market.btn.click_cycle", &[])),
                );
                let sort_lbl = i18n.tr(&self.locale, sort.i18n_key(), &[]);
                canvas.set_spec(
                    BTN_SORT,
                    GuiItemSpec::new("minecraft:comparator", 1)
                        .name(i18n.tr(&self.locale, "market.btn.sort", &[("sort", &sort_lbl)]))
                        .add_lore(i18n.tr(&self.locale, "market.btn.click_cycle", &[])),
                );
            }
            MarketTab::Orders => {
                let all = self.orders.query(search.as_deref(), None);
                total_items = all.len();
                pag = Pagination::new(requested_page, PER_PAGE, total_items);
                self.page.store(pag.clamped_page(), Ordering::Relaxed);
                for (i, order) in all[pag.range()].iter().enumerate() {
                    let slot_idx = CONTENT_START + i as u32;
                    canvas.set_spec(slot_idx, self.render_order_spec(order));
                    actions[i] = Some(RenderedSlotAction::Order(order.id));
                }
            }
            MarketTab::MyDeals => {
                let my_listings = if auction_on {
                    self.auction
                        .query(ListingCategory::All, ListingSort::Newest, None, Some(self.viewer))
                } else {
                    Vec::new()
                };
                let my_orders = if orders_on {
                    self.orders.query(None, Some(self.viewer))
                } else {
                    Vec::new()
                };
                enum MyDealItem {
                    Listing(Listing),
                    Order(BuyOrder),
                }
                let mut combined = Vec::with_capacity(my_listings.len() + my_orders.len());
                for l in my_listings {
                    combined.push(MyDealItem::Listing(l));
                }
                for o in my_orders {
                    combined.push(MyDealItem::Order(o));
                }

                total_items = combined.len();
                pag = Pagination::new(requested_page, PER_PAGE, total_items);
                self.page.store(pag.clamped_page(), Ordering::Relaxed);
                for (i, deal) in combined[pag.range()].iter().enumerate() {
                    let slot_idx = CONTENT_START + i as u32;
                    match deal {
                        MyDealItem::Listing(l) => {
                            let price_s = self.ledger.format_money(l.price);
                            let time_s = self.format_remaining(l.expires_at);
                            canvas.set_spec(
                                slot_idx,
                                GuiItemSpec::new(&l.item_key, l.item.count().clamp(1, 64) as u8)
                                    .name(i18n.tr(
                                        &self.locale,
                                        "market.my.listing_title",
                                        &[("item", &l.item_label)],
                                    ))
                                    .lore([
                                        i18n.tr(
                                            &self.locale,
                                            "market.lore.price",
                                            &[("price", &price_s)],
                                        ),
                                        i18n.tr(
                                            &self.locale,
                                            "market.lore.expires",
                                            &[("time", &time_s)],
                                        ),
                                        "".to_owned(),
                                        i18n.tr(&self.locale, "market.my.click_cancel", &[]),
                                    ]),
                            );
                            actions[i] = Some(RenderedSlotAction::CancelListing(l.id));
                        }
                        MyDealItem::Order(o) => {
                            let unit_s = self.ledger.format_money(o.unit_price);
                            let escrow_s = self.ledger.format_money(o.escrow_remaining);
                            let rem_s = o.remaining_qty.to_string();
                            canvas.set_spec(
                                slot_idx,
                                GuiItemSpec::new(&o.item_key, 1)
                                    .name(i18n.tr(
                                        &self.locale,
                                        "market.my.order_title",
                                        &[("item", short_item_key(&o.item_key))],
                                    ))
                                    .lore([
                                        i18n.tr(
                                            &self.locale,
                                            "orders.gui.unit_price",
                                            &[("price", &unit_s)],
                                        ),
                                        i18n.tr(
                                            &self.locale,
                                            "orders.gui.escrow",
                                            &[("amount", &escrow_s)],
                                        ),
                                        i18n.tr(
                                            &self.locale,
                                            "orders.gui.remaining",
                                            &[("remaining", &rem_s), ("total", &o.total_qty.to_string())],
                                        ),
                                        "".to_owned(),
                                        i18n.tr(&self.locale, "market.my.click_cancel", &[]),
                                    ]),
                            );
                            actions[i] = Some(RenderedSlotAction::CancelOrder(o.id));
                        }
                    }
                }
            }
            MarketTab::Mailbox => {
                let entries = self.mailbox.list(self.viewer);
                total_items = entries.len();
                pag = Pagination::new(requested_page, PER_PAGE, total_items);
                self.page.store(pag.clamped_page(), Ordering::Relaxed);
                for (i, entry) in entries[pag.range()].iter().enumerate() {
                    let slot_idx = CONTENT_START + i as u32;
                    canvas.set(slot_idx, self.render_mail_slot(entry).await);
                    actions[i] = Some(RenderedSlotAction::ClaimMail(entry.id));
                }

                if total_items > 0 {
                    canvas.set_spec(
                        BTN_CATEGORY_OR_CLAIM_ALL,
                        GuiItemSpec::new("minecraft:hopper_minecart", 1)
                            .name(i18n.tr(&self.locale, "mail.gui.claim_all", &[]))
                            .glint(true),
                    );
                }
            }
        }

        // Сохраняем карту действий слотов и актуальное число страниц
        {
            let mut v = self.view.lock().unwrap_or_else(PoisonError::into_inner);
            v.slot_actions = actions;
            v.total_pages = pag.total_pages();
        }

        // Поиск (для Listings и Orders)
        if matches!(tab, MarketTab::Listings | MarketTab::Orders) {
            let query_lbl = search
                .as_deref()
                .filter(|s| !s.is_empty())
                .unwrap_or("-");
            canvas.set_spec(
                BTN_SEARCH,
                GuiItemSpec::new("minecraft:spyglass", 1)
                    .name(i18n.tr(
                        &self.locale,
                        "market.btn.search",
                        &[("query", query_lbl)],
                    ))
                    .add_lore(i18n.tr(&self.locale, "market.btn.search_lore", &[]))
                    .glint(search.is_some()),
            );
        }

        // Навигация и баланс
        if pag.has_prev() {
            canvas.set_spec(
                BTN_PREV,
                GuiItemSpec::new("minecraft:arrow", 1)
                    .name(i18n.tr(&self.locale, "gui.prev_page", &[])),
            );
        }
        if pag.has_next() {
            canvas.set_spec(
                BTN_NEXT,
                GuiItemSpec::new("minecraft:arrow", 1)
                    .name(i18n.tr(&self.locale, "gui.next_page", &[])),
            );
        }

        let bal_s = self
            .ledger
            .balance(self.viewer)
            .await
            .map(|m| self.ledger.format_money(m))
            .unwrap_or_else(|_| "?".to_owned());
        let cur_p = (pag.clamped_page() + 1).to_string();
        let tot_p = pag.total_pages().to_string();
        canvas.set_spec(
            BTN_INFO,
            GuiItemSpec::new("minecraft:book", 1)
                .name(i18n.tr(
                    &self.locale,
                    "gui.page_info",
                    &[("page", &cur_p), ("pages", &tot_p)],
                ))
                .add_lore(i18n.tr(
                    &self.locale,
                    "market.btn.balance",
                    &[("balance", &bal_s)],
                )),
        );

        canvas.set_spec(
            BTN_REFRESH,
            GuiItemSpec::new("minecraft:sunflower", 1)
                .name(i18n.tr(&self.locale, "market.btn.refresh", &[])),
        );

        canvas.build()
    }

    async fn on_click(&self, ctx: &GuiClickContext<'_>) -> ClickOutcome {
        if !ctx.is_top_inventory() {
            return ClickOutcome::Cancel;
        }
        let slot = ctx.raw_slot as u32;
        let prefix = self.app.prefix();
        let (auction_on, orders_on) = self
            .app
            .config
            .read(|c| (c.modules.auction, c.modules.buy_orders));

        // Переключение вкладок
        match slot {
            TAB_LISTINGS if auction_on => {
                self.view.lock().unwrap_or_else(PoisonError::into_inner).tab = MarketTab::Listings;
                self.page.store(0, Ordering::Relaxed);
                return ClickOutcome::CancelAndRefresh;
            }
            TAB_ORDERS if orders_on => {
                self.view.lock().unwrap_or_else(PoisonError::into_inner).tab = MarketTab::Orders;
                self.page.store(0, Ordering::Relaxed);
                return ClickOutcome::CancelAndRefresh;
            }
            TAB_MY_DEALS => {
                self.view.lock().unwrap_or_else(PoisonError::into_inner).tab = MarketTab::MyDeals;
                self.page.store(0, Ordering::Relaxed);
                return ClickOutcome::CancelAndRefresh;
            }
            TAB_MAILBOX => {
                self.view.lock().unwrap_or_else(PoisonError::into_inner).tab = MarketTab::Mailbox;
                self.page.store(0, Ordering::Relaxed);
                return ClickOutcome::CancelAndRefresh;
            }
            BTN_PREV => {
                let cur = self.page.load(Ordering::Relaxed);
                if cur > 0 {
                    self.page.store(cur - 1, Ordering::Relaxed);
                    return ClickOutcome::CancelAndRefresh;
                }
                return ClickOutcome::Cancel;
            }
            BTN_NEXT => {
                let total_pages = self
                    .view
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .total_pages;
                let cur = self.page.load(Ordering::Relaxed);
                if cur + 1 < total_pages {
                    self.page.store(cur + 1, Ordering::Relaxed);
                    return ClickOutcome::CancelAndRefresh;
                }
                return ClickOutcome::Cancel;
            }
            BTN_REFRESH => {
                return ClickOutcome::CancelAndRefresh;
            }
            BTN_CATEGORY_OR_CLAIM_ALL => {
                let tab = self.view.lock().unwrap_or_else(PoisonError::into_inner).tab;
                if tab == MarketTab::Listings {
                    let mut v = self.view.lock().unwrap_or_else(PoisonError::into_inner);
                    v.category = v.category.next();
                    self.page.store(0, Ordering::Relaxed);
                    return ClickOutcome::CancelAndRefresh;
                }
                if tab == MarketTab::Mailbox {
                    let report = self.mailbox.claim_all(ctx.player, &self.ledger).await;
                    let items_s = report.items_claimed.to_string();
                    let cur_s = self.ledger.format_money(report.currency_claimed);
                    let rem_s = report.remaining.to_string();
                    let msg = self.app.i18n.tr(
                        &self.locale,
                        "mail.claimed_all",
                        &[("items", &items_s), ("currency", &cur_s), ("remaining", &rem_s)],
                    );
                    prefix.send(ctx.player, &msg);
                    return ClickOutcome::CancelAndRefresh;
                }
                return ClickOutcome::Cancel;
            }
            BTN_SORT => {
                let mut v = self.view.lock().unwrap_or_else(PoisonError::into_inner);
                if v.tab == MarketTab::Listings {
                    v.sort = v.sort.next();
                    self.page.store(0, Ordering::Relaxed);
                    return ClickOutcome::CancelAndRefresh;
                }
                return ClickOutcome::Cancel;
            }
            BTN_SEARCH => {
                let tab = self.view.lock().unwrap_or_else(PoisonError::into_inner).tab;
                if !matches!(tab, MarketTab::Listings | MarketTab::Orders) {
                    return ClickOutcome::Cancel;
                }
                if matches!(ctx.click_type, ClickType::Right | ClickType::ShiftRight) {
                    self.view
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .search = None;
                    self.page.store(0, Ordering::Relaxed);
                    return ClickOutcome::CancelAndRefresh;
                }
                if let Some(gui) = self.app.gui() {
                    let prompt_txt = self.app.i18n.tr(&self.locale, "market.prompt.search", &[]);
                    let next_screen_in = Arc::new(self.clone_for_reopen());
                    let next_screen_cancel = Arc::clone(&next_screen_in);
                    let app_in = Arc::clone(&self.app);
                    let app_cancel = Arc::clone(&self.app);

                    let req = PromptRequest::new(
                        ctx.player,
                        format!("{}{prompt_txt}", prefix.raw()),
                        25,
                        move |pctx| {
                            let app = Arc::clone(&app_in);
                            let sc = Arc::clone(&next_screen_in);
                            async move {
                                let q = pctx.message.trim().to_owned();
                                {
                                    let mut v = sc.view.lock().unwrap_or_else(PoisonError::into_inner);
                                    v.search = if q.is_empty() || q == "-" { None } else { Some(q) };
                                }
                                sc.page.store(0, Ordering::Relaxed);
                                if let (Some(gui), Some(player)) = (app.gui(), pctx.player()) {
                                    gui.open(&pctx.server, &player, sc.clone_for_reopen()).await;
                                }
                            }
                        },
                    )
                    .on_cancel(move |cctx| {
                        let app = Arc::clone(&app_cancel);
                        let sc = Arc::clone(&next_screen_cancel);
                        async move {
                            if let Some(srv) = cctx.server
                                && let (Some(gui), Some(player)) =
                                    (app.gui(), srv.get_player_by_uuid(cctx.player_uuid.to_wit()))
                            {
                                gui.open(&srv, &player, sc.clone_for_reopen()).await;
                            }
                        }
                    });
                    gui.prompts().ask(req).await;
                }
                return ClickOutcome::Cancel;
            }
            _ => {}
        }

        // Контентные клики (9..45)
        if !(CONTENT_START..CONTENT_END).contains(&slot) {
            return ClickOutcome::Cancel;
        }
        let idx = (slot - CONTENT_START) as usize;
        let action = self
            .view
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .slot_actions
            .get(idx)
            .cloned()
            .flatten();

        let Some(action) = action else {
            return ClickOutcome::Cancel;
        };

        match action {
            RenderedSlotAction::Listing(listing_id) => {
                let Some(listing) = self.auction.get_listing(listing_id) else {
                    let msg = self.app.i18n.tr(&self.locale, "ah.err.already_sold", &[]);
                    prefix.send(ctx.player, &msg);
                    return ClickOutcome::CancelAndRefresh;
                };

                // Shift+ПКМ админа — немедленно снять лот
                if matches!(ctx.click_type, ClickType::ShiftRight)
                    && ctx
                        .player
                        .has_permission(self.app.perms.node("admin"))
                        .await
                {
                    match self.auction.cancel_listing(ctx.player, listing_id, true).await {
                        Ok(l) => {
                            let msg = self.app.i18n.tr(
                                &self.locale,
                                "ah.cancelled",
                                &[("item", &l.item_label)],
                            );
                            prefix.send(ctx.player, &msg);
                        }
                        Err(err) => send_market_error(&self.app, &self.ledger, ctx.player, &self.locale, &err),
                    }
                    return ClickOutcome::CancelAndRefresh;
                }

                // ПКМ по шалкеру — безопасный Read-Only просмотр содержимого 3×9
                if matches!(ctx.click_type, ClickType::Right)
                    && is_shulker_box_key(&listing.item_key)
                {
                    let back = self.clone_for_reopen();
                    return ClickOutcome::reopen(ShulkerPreviewScreen {
                        app: Arc::clone(&self.app),
                        locale: self.locale.clone(),
                        title_label: listing.item_label.clone(),
                        shulker_nbt: listing.item.nbt.clone(),
                        back: Arc::new(back),
                    });
                }

                // Свой лот -> быстрая отмена по клику
                if listing.seller == self.viewer {
                    match self.auction.cancel_listing(ctx.player, listing_id, false).await {
                        Ok(l) => {
                            let msg = self.app.i18n.tr(
                                &self.locale,
                                "ah.cancelled",
                                &[("item", &l.item_label)],
                            );
                            prefix.send(ctx.player, &msg);
                        }
                        Err(err) => send_market_error(&self.app, &self.ledger, ctx.player, &self.locale, &err),
                    }
                    return ClickOutcome::CancelAndRefresh;
                }

                // Дорогая покупка -> ConfirmScreen
                let threshold = self.app.config.read(|c| {
                    c.ledger
                        .currency
                        .parse_amount(&c.auction.confirm_buy_threshold)
                        .unwrap_or(Money::from_minor(50_000))
                });
                if listing.price >= threshold {
                    let price_s = self.ledger.format_money(listing.price);
                    let title = self.app.i18n.tr(&self.locale, "ah.confirm.title", &[]);
                    let prompt = GuiItemSpec::new(&listing.item_key, listing.item.count().clamp(1, 64) as u8)
                        .name(format!("&e{}", listing.item_label))
                        .add_lore(self.app.i18n.tr(
                            &self.locale,
                            "ah.confirm.price",
                            &[("price", &price_s)],
                        ))
                        .add_lore(self.app.i18n.tr(
                            &self.locale,
                            "market.lore.seller",
                            &[("player", &listing.seller_name)],
                        ));

                    let app_c = Arc::clone(&self.app);
                    let ledger_c = Arc::clone(&self.ledger);
                    let auction_c = Arc::clone(&self.auction);
                    let loc_c = self.locale.clone();
                    let back_ok = Arc::new(self.clone_for_reopen());
                    let back_cancel = Arc::clone(&back_ok);

                    let confirm = ConfirmScreen::new(title, prompt)
                        .confirm_item(
                            GuiItemSpec::new("minecraft:lime_concrete", 1)
                                .name(self.app.i18n.tr(&self.locale, "gui.confirm", &[])),
                        )
                        .cancel_item(
                            GuiItemSpec::new("minecraft:red_concrete", 1)
                                .name(self.app.i18n.tr(&self.locale, "gui.cancel", &[])),
                        )
                        .on_confirm(move |cctx| {
                            let app = Arc::clone(&app_c);
                            let ledger = Arc::clone(&ledger_c);
                            let auction = Arc::clone(&auction_c);
                            let loc = loc_c.clone();
                            let back = Arc::clone(&back_ok);
                            Box::pin(async move {
                                execute_buy(&app, &ledger, &auction, cctx.server, cctx.player, &loc, listing_id)
                                    .await;
                                ClickOutcome::reopen(back.clone_for_reopen())
                            })
                        })
                        .on_cancel(move |_cctx| {
                            let back = Arc::clone(&back_cancel);
                            Box::pin(async move { ClickOutcome::reopen(back.clone_for_reopen()) })
                        });
                    return ClickOutcome::reopen(confirm);
                }

                execute_buy(
                    &self.app,
                    &self.ledger,
                    &self.auction,
                    ctx.server,
                    ctx.player,
                    &self.locale,
                    listing_id,
                )
                .await;
                ClickOutcome::CancelAndRefresh
            }
            RenderedSlotAction::Order(order_id) => {
                let qty = match ctx.click_type {
                    ClickType::Left => 1,
                    ClickType::ShiftLeft => 64,
                    ClickType::Right | ClickType::ShiftRight => u32::MAX,
                    _ => return ClickOutcome::Cancel,
                };
                match self
                    .orders
                    .fill_order(ctx.server, ctx.player, order_id, qty)
                    .await
                {
                    Ok(out) => {
                        let net_s = self.ledger.format_money(out.net);
                        let qty_s = out.filled_qty.to_string();
                        let msg = self.app.i18n.tr(
                            &self.locale,
                            "orders.filled_self",
                            &[
                                ("qty", &qty_s),
                                ("item", short_item_key(&out.item_key)),
                                ("amount", &net_s),
                            ],
                        );
                        prefix.send(ctx.player, &msg);
                    }
                    Err(err) => send_market_error(&self.app, &self.ledger, ctx.player, &self.locale, &err),
                }
                ClickOutcome::CancelAndRefresh
            }
            RenderedSlotAction::CancelListing(listing_id) => {
                match self.auction.cancel_listing(ctx.player, listing_id, false).await {
                    Ok(l) => {
                        let msg = self.app.i18n.tr(
                            &self.locale,
                            "ah.cancelled",
                            &[("item", &l.item_label)],
                        );
                        prefix.send(ctx.player, &msg);
                    }
                    Err(err) => send_market_error(&self.app, &self.ledger, ctx.player, &self.locale, &err),
                }
                ClickOutcome::CancelAndRefresh
            }
            RenderedSlotAction::CancelOrder(order_id) => {
                match self.orders.cancel_order(ctx.player, order_id, false).await {
                    Ok((o, refund)) => {
                        let ref_s = self.ledger.format_money(refund);
                        let msg = self.app.i18n.tr(
                            &self.locale,
                            "orders.cancelled",
                            &[
                                ("item", short_item_key(&o.item_key)),
                                ("amount", &ref_s),
                            ],
                        );
                        prefix.send(ctx.player, &msg);
                    }
                    Err(err) => send_market_error(&self.app, &self.ledger, ctx.player, &self.locale, &err),
                }
                ClickOutcome::CancelAndRefresh
            }
            RenderedSlotAction::ClaimMail(mail_id) => {
                match self.mailbox.claim_one(ctx.player, &self.ledger, mail_id).await {
                    ClaimOutcome::ClaimedItem { item_label, count } => {
                        let msg = self.app.i18n.tr(
                            &self.locale,
                            "mail.claimed_item",
                            &[("count", &count.to_string()), ("item", &item_label)],
                        );
                        prefix.send(ctx.player, &msg);
                    }
                    ClaimOutcome::ClaimedCurrency { amount } => {
                        let amt_s = self.ledger.format_money(amount);
                        let msg = self.app.i18n.tr(
                            &self.locale,
                            "mail.claimed_currency",
                            &[("amount", &amt_s)],
                        );
                        prefix.send(ctx.player, &msg);
                    }
                    ClaimOutcome::PartiallyClaimed {
                        delivered_count,
                        remaining_count,
                    } => {
                        let msg = self.app.i18n.tr(
                            &self.locale,
                            "mail.claimed_partial",
                            &[
                                ("delivered", &delivered_count.to_string()),
                                ("remaining", &remaining_count.to_string()),
                            ],
                        );
                        prefix.send(ctx.player, &msg);
                    }
                    ClaimOutcome::InventoryFull => {
                        let msg = self.app.i18n.tr(&self.locale, "mail.err.inventory_full", &[]);
                        prefix.send(ctx.player, &msg);
                    }
                    ClaimOutcome::Busy | ClaimOutcome::NotFound => {}
                    ClaimOutcome::Error(err) => {
                        let msg = self
                            .app
                            .i18n
                            .tr(&self.locale, "error.ledger", &[("reason", &err)]);
                        prefix.send(ctx.player, &msg);
                    }
                }
                ClickOutcome::CancelAndRefresh
            }
        }
    }
}

/// Безопасный Read-Only 4×9 экран предпросмотра содержимого шалкер-бокса (27 слотов + кнопка «Назад»).
struct ShulkerPreviewScreen {
    app: Arc<ExaApp<EconomyConfig>>,
    locale: String,
    title_label: String,
    shulker_nbt: SerializableNbtTree,
    back: Arc<MarketGuiScreen>,
}

impl GuiScreen for ShulkerPreviewScreen {
    fn screen_type(&self) -> Screen {
        Screen::Generic9x4
    }

    fn policy(&self) -> ClickPolicy {
        ClickPolicy::ReadOnly
    }

    fn title(&self, _ctx: &GuiContext<'_>) -> TextComponent {
        legacy(&self.app.i18n.tr(
            &self.locale,
            "ah.shulker_preview.title",
            &[("item", &self.title_label)],
        ))
    }

    async fn render(&self, _ctx: &GuiContext<'_>) -> Vec<(u32, GuiSlot)> {
        let mut canvas = GuiCanvas::new(4);
        let slots = extract_container_slots(&self.shulker_nbt, 27);
        for (idx, opt_tree) in slots.into_iter().enumerate() {
            if let Some(tree) = opt_tree
                && let Some(stack) = ItemStack::from_nbt(&NbtTree::from(&tree))
            {
                canvas.set_raw(idx as u32, stack);
            }
        }

        let pane = GuiItemSpec::new("minecraft:gray_stained_glass_pane", 1).name(" ");
        for s in 27..36u32 {
            canvas.set_spec(s, pane.clone());
        }
        canvas.set_spec(
            31,
            GuiItemSpec::new("minecraft:arrow", 1)
                .name(self.app.i18n.tr(&self.locale, "gui.back", &[])),
        );
        canvas.build()
    }

    async fn on_click(&self, ctx: &GuiClickContext<'_>) -> ClickOutcome {
        if ctx.is_top_inventory() && ctx.raw_slot == 31 {
            return ClickOutcome::reopen(self.back.clone_for_reopen());
        }
        ClickOutcome::Cancel
    }
}

async fn execute_buy(
    app: &ExaApp<EconomyConfig>,
    ledger: &EconomyLedger,
    auction: &AuctionService,
    server: &Server,
    player: &Player,
    locale: &str,
    listing_id: u64,
) {
    let prefix = app.prefix();
    match auction.buy_listing(server, player, listing_id).await {
        Ok(out) => {
            let price_s = ledger.format_money(out.listing.price);
            let msg = app.i18n.tr(
                locale,
                "ah.bought",
                &[("item", &out.listing.item_label), ("price", &price_s)],
            );
            prefix.send(player, &msg);
            if !out.delivered_to_inventory {
                let m = app.i18n.tr(locale, "ah.bought_mailbox", &[]);
                prefix.send(player, &m);
            }
        }
        Err(err) => send_market_error(app, ledger, player, locale, &err),
    }
}

pub fn send_market_error(
    app: &ExaApp<EconomyConfig>,
    ledger: &EconomyLedger,
    player: &Player,
    locale: &str,
    err: &MarketError,
) {
    let prefix = app.prefix();
    let msg = match err {
        MarketError::EmptyHand => app.i18n.tr(locale, "market.err.empty_hand", &[]),
        MarketError::BlacklistedItem => app.i18n.tr(locale, "market.err.blacklisted_item", &[]),
        MarketError::BlacklistedWorld => app.i18n.tr(locale, "market.err.blacklisted_world", &[]),
        MarketError::InvalidItem => app.i18n.tr(locale, "market.err.invalid_item", &[]),
        MarketError::InvalidPrice { min, max } => app.i18n.tr(
            locale,
            "market.err.invalid_price",
            &[
                ("min", &ledger.format_money(*min)),
                ("max", &ledger.format_money(*max)),
            ],
        ),
        MarketError::InvalidQuantity { max } => app.i18n.tr(
            locale,
            "market.err.invalid_qty",
            &[("max", &max.to_string())],
        ),
        MarketError::LimitReached { limit } => app.i18n.tr(
            locale,
            "market.err.limit_reached",
            &[("limit", &limit.to_string())],
        ),
        MarketError::NotFound => app.i18n.tr(locale, "market.err.not_found", &[]),
        MarketError::AlreadySold => app.i18n.tr(locale, "ah.err.already_sold", &[]),
        MarketError::OwnDeal => app.i18n.tr(locale, "market.err.own_deal", &[]),
        MarketError::NotOwner => app.i18n.tr(locale, "market.err.not_owner", &[]),
        MarketError::NoMatchingVanillaItems => {
            app.i18n.tr(locale, "orders.err.no_matching_items", &[])
        }
        MarketError::Ledger(le) => match le {
            crate::ledger::LedgerError::InsufficientFunds { need, .. } => app.i18n.tr(
                locale,
                "error.insufficient_funds",
                &[("amount", &ledger.format_money(*need))],
            ),
            crate::ledger::LedgerError::AccountFrozen => {
                app.i18n.tr(locale, "error.account_frozen", &[])
            }
            crate::ledger::LedgerError::MaxBalanceExceeded => {
                app.i18n.tr(locale, "error.max_balance", &[])
            }
            other => app
                .i18n
                .tr(locale, "error.ledger", &[("reason", &other.to_string())]),
        },
        MarketError::Storage(s) => app.i18n.tr(locale, "error.ledger", &[("reason", s)]),
    };
    prefix.send(player, &msg);
}
