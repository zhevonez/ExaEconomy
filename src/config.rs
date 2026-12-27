use std::collections::BTreeMap;

use exa_core::prelude::*;
use serde::{Deserialize, Serialize};

use crate::item_util::short_item_key;

/// Корневая конфигурация плагина ExaEconomy (`config.json`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct EconomyConfig {
    pub general: GeneralConfig,
    pub modules: ModulesConfig,
    pub ledger: LedgerConfig,
    pub trade: TradeConfig,
    pub shop: ShopConfig,
    pub auction: AuctionConfig,
    pub buy_orders: BuyOrdersConfig,
    pub mailbox: MailboxConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GeneralConfig {
    pub default_language: String,
    pub prefix: String,
    pub audit_log_enabled: bool,
    pub audit_max_size_mb: u64,
    pub audit_max_archives: usize,
}

impl Default for GeneralConfig {
    fn default() -> Self {
        Self {
            default_language: "en_us".to_owned(),
            prefix: "&8[&6&lExaEconomy&8] &r".to_owned(),
            audit_log_enabled: true,
            audit_max_size_mb: 10,
            audit_max_archives: 5,
        }
    }
}

/// Переключатели независимых подсистем (при `false` команды/подписки/задачи не регистрируются).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ModulesConfig {
    pub economy_commands: bool,
    pub banknotes: bool,
    pub trade: bool,
    pub shop: bool,
    pub auction: bool,
    pub buy_orders: bool,
    pub ipc_server: bool,
}

impl Default for ModulesConfig {
    fn default() -> Self {
        Self {
            economy_commands: true,
            banknotes: true,
            trade: true,
            shop: true,
            auction: true,
            buy_orders: true,
            ipc_server: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LedgerConfig {
    /// `"internal"` (по умолчанию) или `"pvault"` (требует фичу `pvault` и плагин PVault).
    pub backend: String,
    pub currency: CurrencyConfig,
    /// Дополнительные валюты сервера (`id -> CurrencyConfig`, например `gems`, `tokens`).
    pub extra_currencies: BTreeMap<String, CurrencyConfig>,
    pub treasury_enabled: bool,
    /// Доля налогов (0..=100%), направляемая в казну сервера.
    pub treasury_tax_share_percent: f64,
    pub banknotes_min_amount: String,
    pub banknotes_max_amount: String,
    pub pay_tax_percent: f64,
    pub pay_min_amount: String,
    pub pay_confirm_threshold: String,
    pub pay_cooldown_secs: u64,
    pub wal_compact_threshold: usize,
    pub autosave_period_ticks: u64,
    pub autosave_max_files_per_tick: usize,
    pub idle_evict_secs: u64,
}

impl Default for LedgerConfig {
    fn default() -> Self {
        Self {
            backend: "internal".to_owned(),
            currency: CurrencyConfig::default(),
            extra_currencies: BTreeMap::new(),
            treasury_enabled: true,
            treasury_tax_share_percent: 100.0,
            banknotes_min_amount: "1.00".to_owned(),
            banknotes_max_amount: "10000000.00".to_owned(),
            pay_tax_percent: 0.0,
            pay_min_amount: "0.01".to_owned(),
            pay_confirm_threshold: "10000".to_owned(),
            pay_cooldown_secs: 3,
            wal_compact_threshold: 256,
            autosave_period_ticks: 20 * 30,
            autosave_max_files_per_tick: 16,
            idle_evict_secs: 15 * 60,
        }
    }
}

impl LedgerConfig {
    /// Ищет валюту по идентификатору (`None`/пустая строка -> основная валюта).
    /// Возвращает `(canonical_id, config, is_primary)`.
    #[must_use]
    pub fn find_currency(&self, requested: Option<&str>) -> Option<(String, CurrencyConfig, bool)> {
        let primary_id = self.currency.id.trim().to_ascii_lowercase();
        let req = match requested.map(str::trim).filter(|s| !s.is_empty()) {
            None => return Some((primary_id, self.currency.clone(), true)),
            Some(s) => s,
        };
        if req.eq_ignore_ascii_case(&self.currency.id) {
            return Some((primary_id, self.currency.clone(), true));
        }
        for (key, cfg) in &self.extra_currencies {
            if key.eq_ignore_ascii_case(req) || cfg.id.eq_ignore_ascii_case(req) {
                let mut resolved = cfg.clone();
                let canonical = key.trim().to_ascii_lowercase();
                if resolved.id.trim().is_empty() {
                    resolved.id = canonical.clone();
                }
                return Some((canonical, resolved, false));
            }
        }
        None
    }

    /// Возвращает список всех настроенных валют (основная всегда первой).
    #[must_use]
    pub fn list_currencies(&self) -> Vec<(String, CurrencyConfig, bool)> {
        let mut out = Vec::with_capacity(1 + self.extra_currencies.len());
        let primary_id = self.currency.id.trim().to_ascii_lowercase();
        out.push((primary_id.clone(), self.currency.clone(), true));
        for (key, cfg) in &self.extra_currencies {
            let canonical = key.trim().to_ascii_lowercase();
            if canonical.is_empty() || canonical == primary_id {
                continue;
            }
            let mut resolved = cfg.clone();
            if resolved.id.trim().is_empty() {
                resolved.id = canonical.clone();
            }
            out.push((canonical, resolved, false));
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CurrencyConfig {
    /// Идентификатор основной валюты (задел под мультивалютность в v2).
    pub id: String,
    pub symbol: String,
    pub symbol_before: bool,
    pub decimals: u8,
    pub thousands_separator: String,
    pub starting_balance: String,
    pub max_balance: String,
}

impl Default for CurrencyConfig {
    fn default() -> Self {
        Self {
            id: "coins".to_owned(),
            symbol: "$".to_owned(),
            symbol_before: true,
            decimals: 2,
            thousands_separator: ",".to_owned(),
            starting_balance: "100.00".to_owned(),
            max_balance: "1000000000.00".to_owned(),
        }
    }
}

impl CurrencyConfig {
    #[must_use]
    pub fn clamped_decimals(&self) -> u8 {
        self.decimals.min(6)
    }

    /// Парсит сумму валюты (поддерживает разделители и суффиксы `k`/`m`/`b`, например `10k`, `2.5m`, `1b`).
    #[must_use]
    pub fn parse_amount(&self, raw: &str) -> Option<Money> {
        let clean = raw
            .trim()
            .trim_start_matches(&self.symbol)
            .trim_end_matches(&self.symbol)
            .replace([',', ' ', '_'], "");
        if clean.is_empty() {
            return None;
        }
        let dec = self.clamped_decimals();
        let (body, shift) = match clean.as_bytes().last().copied() {
            Some(b'k' | b'K') => (&clean[..clean.len() - 1], 3u8),
            Some(b'm' | b'M') => (&clean[..clean.len() - 1], 6u8),
            Some(b'b' | b'B') => (&clean[..clean.len() - 1], 9u8),
            _ => (clean.as_str(), 0u8),
        };
        Money::parse_decimal(body, dec + shift)
    }

    #[must_use]
    pub fn format_amount(&self, amount: Money) -> String {
        let dec = self.clamped_decimals();
        let num = if let Some(sep) = self.thousands_separator.chars().next() {
            amount.format_grouped(dec, sep)
        } else {
            amount.format_fixed(dec)
        };
        if self.symbol.is_empty() {
            num
        } else if self.symbol_before {
            format!("{}{num}", self.symbol)
        } else {
            format!("{num}{}", self.symbol)
        }
    }

    #[must_use]
    pub fn starting_money(&self) -> Money {
        self.parse_amount(&self.starting_balance)
            .filter(|m| m.is_non_negative())
            .unwrap_or(Money::ZERO)
    }

    #[must_use]
    pub fn max_money(&self) -> Money {
        self.parse_amount(&self.max_balance)
            .filter(|m| m.is_positive())
            .unwrap_or(Money::from_minor(100_000_000_000))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TradeConfig {
    pub request_timeout_secs: u64,
    /// Максимальная дистанция в блоках (`0` = без ограничения).
    pub max_distance: f64,
    pub cross_world: bool,
    pub countdown_secs: u64,
    pub cancel_on_damage: bool,
    pub tax_percent: f64,
    pub prompt_timeout_secs: u64,
}

impl Default for TradeConfig {
    fn default() -> Self {
        Self {
            request_timeout_secs: 45,
            max_distance: 32.0,
            cross_world: false,
            countdown_secs: 3,
            cancel_on_damage: true,
            tax_percent: 0.0,
            prompt_timeout_secs: 25,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ShopConfig {
    pub dynamic_pricing_enabled: bool,
    pub price_decay_interval_secs: u64,
    pub price_decay_step_percent: f64,
    /// Карта `perm_suffix -> multiplier` (проверяется `ExaEconomy:sell.multiplier.<suffix>`).
    pub sell_multipliers: BTreeMap<String, f64>,
    pub daily_deals_enabled: bool,
    pub daily_deals_count: usize,
    pub daily_deal_buy_discount_percent: f64,
    pub daily_deal_sell_bonus_percent: f64,
}

impl Default for ShopConfig {
    fn default() -> Self {
        let mut sell_multipliers = BTreeMap::new();
        sell_multipliers.insert("vip".to_owned(), 1.10);
        sell_multipliers.insert("mvp".to_owned(), 1.25);
        Self {
            dynamic_pricing_enabled: true,
            price_decay_interval_secs: 300,
            price_decay_step_percent: 2.0,
            sell_multipliers,
            daily_deals_enabled: true,
            daily_deals_count: 3,
            daily_deal_buy_discount_percent: 15.0,
            daily_deal_sell_bonus_percent: 20.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AuctionConfig {
    pub default_duration_hours: u64,
    pub max_duration_hours: u64,
    pub listing_fee_flat: String,
    pub listing_fee_percent: f64,
    pub sales_tax_percent: f64,
    pub min_price: String,
    pub max_price: String,
    pub confirm_buy_threshold: String,
    pub default_limit: usize,
    /// Пороги прав `ExaEconomy:ah.limit.<N>` (проверяются от большего к меньшему).
    pub limit_tiers: Vec<usize>,
    pub blacklisted_items: Vec<String>,
    pub blacklisted_worlds: Vec<String>,
    pub max_history_records: usize,
    pub max_watchlist: usize,
}

impl Default for AuctionConfig {
    fn default() -> Self {
        Self {
            default_duration_hours: 48,
            max_duration_hours: 168,
            listing_fee_flat: "0.00".to_owned(),
            listing_fee_percent: 2.0,
            sales_tax_percent: 5.0,
            min_price: "1.00".to_owned(),
            max_price: "50000000.00".to_owned(),
            confirm_buy_threshold: "500.00".to_owned(),
            default_limit: 5,
            limit_tiers: vec![10, 15, 25, 50],
            blacklisted_items: vec![
                "bedrock".to_owned(),
                "barrier".to_owned(),
                "command_block".to_owned(),
                "structure_block".to_owned(),
            ],
            blacklisted_worlds: Vec::new(),
            max_history_records: 500,
            max_watchlist: 10,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BuyOrdersConfig {
    pub default_duration_hours: u64,
    pub creation_fee_percent: f64,
    pub sales_tax_percent: f64,
    pub min_unit_price: String,
    pub max_unit_price: String,
    pub max_qty_per_order: u32,
    pub default_limit: usize,
    pub limit_tiers: Vec<usize>,
    pub blacklisted_items: Vec<String>,
}

impl Default for BuyOrdersConfig {
    fn default() -> Self {
        Self {
            default_duration_hours: 72,
            creation_fee_percent: 2.0,
            sales_tax_percent: 2.0,
            min_unit_price: "0.01".to_owned(),
            max_unit_price: "10000000.00".to_owned(),
            max_qty_per_order: 2304,
            default_limit: 5,
            limit_tiers: vec![10, 20, 40],
            blacklisted_items: vec![
                "bedrock".to_owned(),
                "barrier".to_owned(),
                "command_block".to_owned(),
                "structure_block".to_owned(),
                "*_shulker_box".to_owned(),
                "shulker_box".to_owned(),
            ],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MailboxConfig {
    pub expired_listing_retention_days: u64,
    pub notify_on_join: bool,
}

impl Default for MailboxConfig {
    fn default() -> Self {
        Self {
            expired_listing_retention_days: 30,
            notify_on_join: true,
        }
    }
}

/// Безопасно конвертирует процент (например `2.5`) в базисные пункты (`250`, до `10_000`).
#[must_use]
pub fn percent_to_bps(percent: f64) -> u32 {
    if !percent.is_finite() || percent <= 0.0 {
        return 0;
    }
    let clamped = percent.min(100.0);
    (clamped * 100.0).round() as u32
}

/// Проверяет, попадает ли ключ предмета под список wildcard-паттернов (`"*_shulker_box"`, `"bedrock"`).
#[must_use]
pub fn matches_item_patterns(raw_key: &str, patterns: &[String]) -> bool {
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return false;
    }
    let short = short_item_key(trimmed);
    for pat in patterns {
        let p = pat.trim();
        if p.is_empty() {
            continue;
        }
        let p_short = short_item_key(p);
        if let Some(suffix) = p_short.strip_prefix('*') {
            if short.eq_ignore_ascii_case(suffix)
                || short
                    .to_ascii_lowercase()
                    .ends_with(&suffix.to_ascii_lowercase())
            {
                return true;
            }
        } else if let Some(prefix) = p_short.strip_suffix('*') {
            if short
                .to_ascii_lowercase()
                .starts_with(&prefix.to_ascii_lowercase())
            {
                return true;
            }
        } else if short.eq_ignore_ascii_case(p_short) || trimmed.eq_ignore_ascii_case(p) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn currency_parse_and_format_roundtrip() {
        let cur = CurrencyConfig::default();
        assert_eq!(cur.parse_amount("125.5"), Some(Money::from_minor(12_550)));
        assert_eq!(
            cur.parse_amount("$1,250.05"),
            Some(Money::from_minor(125_005))
        );
        assert_eq!(
            cur.format_amount(Money::from_minor(125_005)),
            "$1,250.05"
        );
    }

    #[test]
    fn currency_parse_shorthand_suffixes() {
        let cur = CurrencyConfig::default();
        assert_eq!(cur.parse_amount("10k"), Some(Money::from_minor(1_000_000)));
        assert_eq!(cur.parse_amount("$2.5K"), Some(Money::from_minor(250_000)));
        assert_eq!(cur.parse_amount("1.5m"), Some(Money::from_minor(150_000_000)));
        assert_eq!(cur.parse_amount("1b"), Some(Money::from_minor(100_000_000_000)));
        assert_eq!(cur.parse_amount("k"), None);
        assert_eq!(cur.parse_amount("10kk"), None);
        assert_eq!(cur.parse_amount("999999999b"), None);
    }

    #[test]
    fn wildcard_blacklist_matches() {
        let cfg = BuyOrdersConfig::default();
        assert!(matches_item_patterns("minecraft:red_shulker_box", &cfg.blacklisted_items));
        assert!(matches_item_patterns("minecraft:bedrock", &cfg.blacklisted_items));
        assert!(!matches_item_patterns("minecraft:diamond", &cfg.blacklisted_items));
    }

    #[test]
    fn percent_to_bps_clamps_safely() {
        assert_eq!(percent_to_bps(-5.0), 0);
        assert_eq!(percent_to_bps(2.5), 250);
        assert_eq!(percent_to_bps(150.0), 10_000);
    }
}
