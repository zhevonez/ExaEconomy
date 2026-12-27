/// Встроенный словарь английского языка (`en_us`).
pub const EN_US: &str = r#"{
  "cmd": {
    "root_hint": "&7Use &e/exaeconomy help &7to view all commands.",
    "reload": {
      "ok": "&aExaEconomy config, locales and shop catalogs reloaded!",
      "fail": "&cReload failed: &7{error}"
    },
    "lang": {
      "auto": "&aLanguage set to auto-detect.",
      "set": "&aLanguage switched to &e{locale}&a.",
      "unknown": "&cUnknown language: &e{locale}&c."
    },
    "status": "&7Backend: &e{backend} &8| &7Accounts: &b{accounts} &8| &7Supply: &a{supply} &8| &7Shards: &f{shards} &8| &7Audit queue: &f{audit}",
    "balance": {
      "self": "&7Your balance: &a&l{balance}",
      "other": "&e{player}&7's balance: &a&l{balance}"
    },
    "pay": {
      "sent": "&aSent &e{amount} &ato &f{player}&a.",
      "sent_tax": "&aSent &e{amount} &ato &f{player} &7(tax: &c{tax}&7).",
      "received": "&aYou received &e{amount} &afrom &f{player}&a.",
      "self": "&cYou cannot pay yourself.",
      "disabled": "&cThat player has disabled incoming payments.",
      "min_amount": "&cMinimum transfer amount is &e{amount}&c.",
      "toggle_on": "&aIncoming payments are now &lENABLED&a.",
      "toggle_off": "&eIncoming payments are now &c&lDISABLED&e.",
      "confirm_prompt": "&eConfirm sending &6{amount} &eto &f{player}&e?",
      "confirm_btn": "&a&l[Confirm]",
      "no_pending": "&cYou have no pending payment to confirm.",
      "cooldown": "&cPlease wait &e{seconds}s &cbefore sending another payment."
    },
    "baltop": {
      "header": "&6Richest Players &7(Page &e{page}&7/&e{pages}&7) &8• &7Total: &a{supply}",
      "row": "  &e#{rank} &f{player} &8— &a{balance}",
      "self_rank": "&7Your rank: &e#{rank} &8— &a{balance}",
      "btn_prev": "&e[<- Prev]",
      "btn_next": "&e[Next ->]",
      "hover_page": "&7Click to view page &e{page}",
      "empty": "&7No accounts indexed yet.",
      "unavailable": "&eLeaderboard is unavailable while using an external ledger backend."
    },
    "tx": {
      "header": "&6Your Recent Transactions:",
      "empty": "&7No recent transactions found.",
      "row": "  &8#{id} &e{kind} &7| &a{amount} &7— &f{reason} &8({ago})"
    },
    "cur": {
      "list_header": "&6Your Currency Balances:",
      "list_row": "  &e{id} &7({name}) &8— &a{balance}",
      "bal_self": "&7Your &e{currency} &7balance: &a&l{balance}",
      "bal_other": "&e{player}&7's &e{currency} &7balance: &a&l{balance}"
    },
    "eco": {
      "give": "&aDeposited &e{amount} &ato &f{player} &7(new balance: &a{balance}&7).",
      "giveall_done": "&aDeposited &e{amount} &ato &b{count} &aonline player(s) &7(total: &6{total}&7).",
      "giveall_received": "&aYou received &e{amount} &afrom a server event!",
      "giveall_empty": "&eNo players are currently online.",
      "take": "&eWithdrew &6{amount} &efrom &f{player} &7(new balance: &a{balance}&7).",
      "set": "&aSet &f{player}&a's balance to &e{balance}&a.",
      "reset": "&aReset &f{player}&a's balance to &e{balance}&a.",
      "frozen": "&cAccount &f{player} &chas been frozen.",
      "unfrozen": "&aAccount &f{player} &ahas been unfrozen.",
      "history_header": "&6Recent transactions for &f{player}&6:",
      "history_empty": "&7No recent transactions found.",
      "rebuilt": "&aRebuilt baltop index (&e{count} &aaccounts).",
      "flushed": "&aFlushed ledger, banknotes, summaries and mailbox caches to disk.",
      "prices_reset": "&aReset dynamic shop prices for &e{count} &aitem(s).",
      "treasury": {
        "header": "&6Server Treasury",
        "summary": "&7Balance: &a&l{balance} &8| &7Collected: &e{collected} &8| &7Spent: &c{spent}",
        "source": "&7Source &f{source}&7: &e{amount}",
        "deposited": "&aDeposited &e{amount} &ainto treasury &7(balance: &a{balance}&7).",
        "withdrawn": "&eWithdrew &6{amount} &efrom treasury &7(balance: &a{balance}&7).",
        "payall_done": "&aPaid &e{amount} &ato &b{count} &aonline player(s) from treasury &7(total: &6{total}&7, left: &a{balance}&7)."
      },
      "boost": {
        "started": "&aStarted global shop sell boost &ex{mult} &afor &b{minutes}m&a!",
        "stopped": "&eGlobal shop sell boost has been stopped.",
        "none": "&7There is no active shop sell boost.",
        "invalid": "&cInvalid multiplier. Enter a number between &e1.05 &cand &e5.0&c."
      },
      "metrics": {
        "header": "&6Economy Metrics & 24h Report",
        "supply": "&7Total Supply: &a{supply} &8(&b{accounts} &7accounts)",
        "banknotes": "&7Active Banknotes: &e{count} &8(&a{total}&8)",
        "treasury": "&7Treasury: &a{balance} &8(&7total taxes: &e{collected}&8)",
        "auction": "&7Auction House: &e{active} &7active &8| &724h: &b{sales} &7sales, &a{volume}",
        "orders": "&7Buy Orders: &e{active} &7open &8(&7escrow: &6{escrow}&8)",
        "top_header": "&6Top Traded Items (24h):",
        "top_row": "&e#{rank} &f{item} &8— &b{qty}x &8| &a{volume}"
      }
    }
  },
  "banknote": {
    "item_title": "&6&lBanknote &7— &a&l{amount}",
    "item_lore_issuer": "&7Issued by: &f{player}",
    "item_lore_id": "&8Serial: #{id}",
    "item_lore_hint": "&aRight-Click or /redeem to deposit",
    "issued": "&aIssued banknote &7#{id} &afor &6{amount}&a!",
    "issued_mail": "&eInventory full! Banknote &7#{id} &efor &6{amount} &ewas sent to your &bMailbox&e.",
    "redeemed": "&aRedeemed banknote for &6{amount} &7(from &f{issuer}&7). Balance: &a{balance}&a.",
    "redeemed_mail": "&eAccount busy — banknote payout of &6{amount} &ewas placed in your &bMailbox&e.",
    "err": {
      "not_a_note": "&cHold a valid ExaEconomy banknote in your main hand.",
      "busy": "&eThis banknote is already being processed.",
      "invalid": "&cThis banknote is invalid or has already been redeemed.",
      "range": "&cBanknote amount must be between &e{min} &cand &e{max}&c."
    }
  },
  "help": {
    "about": "Plugin information",
    "lang": "Change personal language",
    "mailbox": "Open your item & currency mailbox",
    "reload": "Reload config, locales and shops",
    "status": "Show economy engine diagnostics",
    "balance": "Check your balance or transaction history",
    "pay": "Transfer money to another player",
    "baltop": "View richest players leaderboard",
    "transactions": "View your recent transaction history",
    "currencies": "View and transfer extra currencies",
    "withdraw": "Convert money into a physical banknote item",
    "redeem": "Deposit the physical banknote in your hand",
    "eco": "Admin economy, treasury, boosts & metrics",
    "trade": "Safe two-panel P2P trading",
    "shop": "Open server shop categories & daily deals",
    "sell": "Sell items via GUI, hand, or full inventory",
    "ah": "Open Auction House, price check & watchlist",
    "orders": "Open Buy Orders exchange or post orders"
  },
  "error": {
    "insufficient_funds": "&cInsufficient funds! Need &e{amount}&c.",
    "account_frozen": "&cThis account is currently frozen.",
    "max_balance": "&cTransaction would exceed the maximum balance limit.",
    "invalid_amount": "&cInvalid currency amount.",
    "invalid_number": "&cPlease enter a valid positive whole number.",
    "player_not_found": "&cPlayer &e{player} &cwas not found.",
    "player_offline": "&cPlayer &e{player} &cis not online.",
    "unknown_currency": "&cUnknown currency '&e{currency}&c'.",
    "ledger": "&cEconomy error: &7{reason}"
  },
  "gui": {
    "back": "&c<- Back",
    "prev": "&e<- Previous",
    "next": "&eNext ->",
    "prev_page": "&e<- Previous Page",
    "next_page": "&eNext Page ->",
    "page_info": "&ePage &b{page}&7/&b{pages}",
    "balance_title": "&6Your Balance: &a{balance}",
    "confirm": "&a&lConfirm",
    "cancel": "&c&lCancel"
  },
  "mail": {
    "join_notify": "&eYou have &6{count} &eunclaimed item(s)/payout(s) in your mailbox! Click or run &b/ah mailbox&e.",
    "join_btn": "&a&l[Open Mailbox]",
    "claimed_item": "&aClaimed &e{count}x {item} &afrom mailbox.",
    "claimed_currency": "&aClaimed &e{amount} &afrom mailbox.",
    "claimed_partial": "&eInventory full! Claimed &a{delivered}&e, &6{remaining} &eremain in mailbox.",
    "claimed_all": "&aClaimed &e{items} &aitem(s) and &e{currency} &a(&7{remaining} remaining&a).",
    "err": {
      "inventory_full": "&cYour inventory is full! Free up a slot to claim this item."
    },
    "gui": {
      "source": "&7Source: &f{source}",
      "note": "&7Note: &e{note}",
      "click_claim": "&aClick to claim",
      "claim_all": "&a&lClaim All",
      "currency_title": "&6Unclaimed Payout: &a{amount}"
    },
    "source": {
      "ah_purchase": "Auction Purchase",
      "ah_expired": "Expired Listing",
      "ah_cancelled": "Cancelled Listing",
      "order_fill": "Buy Order Delivery",
      "order_refund": "Buy Order Refund",
      "trade_return": "Trade Return",
      "shop_overflow": "Shop Delivery",
      "ipc": "External Plugin Delivery",
      "failed_refund": "Escrow / Payout Fallback",
      "banknote": "Physical Banknote"
    }
  },
  "shop": {
    "bought": "&aBought &e{qty}x {item} &afor &6{price}&a.",
    "bought_overflow": "&eInventory was full — remaining items were delivered to your &bMailbox &7(/ah mailbox)&e.",
    "sold": "&aSold &e{qty}x {item} &afor &6{amount}&a.",
    "sold_summary": "&aSold &e{qty} &aitem(s) for &6{amount}&a.",
    "sell_all_done": "&aSold &e{qty} &aitem(s) for &6{amount}&a!",
    "not_buyable": "&cThis item cannot be purchased.",
    "nothing_to_sell": "&eNo eligible vanilla unmodified items found to sell.",
    "quota_reached": "&cDaily sell quota reached for this item.",
    "prompt_buy_qty": "&eType the quantity of &f{item} &eto buy in chat &7(or '&ccancel&7'):",
    "boost": {
      "bossbar": "&6&lShop Sell Boost &ex{mult} &8• &b{time}",
      "started": "&6&lShop Sell Boost! &aAll server shop sales pay &ex{mult} &afor &b{time}&a!",
      "ended": "&eThe global shop sell boost has ended."
    },
    "err": {
      "category_not_found": "&cShop category '&e{category}&c' was not found."
    },
    "gui": {
      "title": "&8Server Shop",
      "cat_title": "&8Shop: &e{category}",
      "cat_items": "&7Items: &f{count}",
      "click_open": "&aClick to browse",
      "daily_deals_btn": "&6&lDaily Deals",
      "daily_deals_hint": "&e{count} &7featured items today — discounts & sell bonuses!",
      "daily_deals_title": "&8Shop: &6Daily Deals",
      "lore_daily_deal": "&6★ Daily Deal! &a-{discount}% buy &8| &e+{bonus}% sell",
      "sell_chest_btn": "&6&lSell Chest",
      "sell_chest_hint": "&7Drop items in to sell in bulk",
      "lore_buy": "&7Buy: &a{price}",
      "lore_sell": "&7Sell: &e{price}",
      "lore_quota": "&7Daily sell quota left: &b{remaining}&7/&f{limit}",
      "lore_controls": [
        "&8[LMB] &7Buy 1  &8|  [Shift+LMB] &7Buy 64",
        "&8[RMB] &7Sell 1 &8|  [Shift+RMB] &7Sell All",
        "&8[MMB] &7Buy custom quantity"
      ]
    },
    "sell_gui": {
      "title": "&8Sell Chest — Drop Items",
      "confirm": "&a&lSell Items (&e{amount}&a&l)",
      "items_ready": "&7Eligible items: &f{count}",
      "cancel": "&c&lCancel & Return Items"
    }
  },
  "trade": {
    "toggle_on": "&aIncoming trade requests are now &lENABLED&a.",
    "toggle_off": "&eIncoming trade requests are now &c&lDISABLED&e.",
    "completed": "&aTrade with &f{player} &acompleted successfully!",
    "completed_tax": "&aTrade with &f{player} &acompleted! &7(Money tax: &c{tax}&7)",
    "overflow_mailbox": "&eSome received items did not fit in your inventory and were placed in your &bMailbox&e.",
    "prompt": {
      "money": "&eEnter the exact money amount to offer in chat &7({seconds}s, or '&ccancel&7'):"
    },
    "req": {
      "sent": "&aTrade request sent to &f{player} &7({seconds}s).",
      "received": "&e&f{player} &ewants to trade with you! &7({seconds}s)",
      "btn_accept": "&a&l[Accept]",
      "btn_deny": "&c&l[Deny]",
      "denied_self": "&eDeclined trade request from &f{player}&e.",
      "denied_other": "&c&f{player} &cdeclined your trade request."
    },
    "cancelled": {
      "manual": "&eTrade was cancelled. All items were returned.",
      "closed": "&eTrade cancelled because a window was closed.",
      "disconnect": "&eTrade cancelled because a player disconnected.",
      "damage": "&cTrade cancelled due to taking damage!",
      "death": "&cTrade cancelled because a player died."
    },
    "err": {
      "self": "&cYou cannot trade with yourself.",
      "already_in_trade": "&cYou are already in an active trade.",
      "target_busy": "&c&f{player} &cis already in a trade.",
      "target_disabled": "&c&f{player} &chas trade requests disabled.",
      "already_sent": "&eYou already sent a pending trade request to &f{player}&e.",
      "no_pending": "&cYou have no pending trade request.",
      "different_world": "&cYou must be in the same world to trade.",
      "too_far": "&cTarget player is too far away (max &e{distance} &cblocks).",
      "offer_full": "&cYour trade offer grid (16 slots) is full.",
      "empty_trade": "&cCannot confirm a completely empty trade.",
      "money_failed": "&cMoney transfer failed during finalization: &7{reason}"
    },
    "gui": {
      "title": "&8Trade with &e{player}",
      "money_sub": "&c- {amount}",
      "money_shift_sub": "&7Shift-Click: &c- {amount}",
      "money_add": "&a+ {amount}",
      "money_shift_add": "&7Shift-Click: &a+ {amount}",
      "my_money": "&6Your Money Offer: &e{amount}",
      "money_custom": "&bSet Exact Amount",
      "money_custom_lore": "&7Click to type a custom amount in chat",
      "partner_money": "&6{player}'s Offer: &e{amount}",
      "partner_typing": "&ePartner is entering an amount in chat...",
      "cancel": "&c&lCancel Trade",
      "ready_off": "&7Not Ready",
      "ready_on": "&a&lReady!",
      "click_ready": "&aClick to mark ready",
      "click_unready": "&eClick to unready",
      "countdown": "&e&lLocking in {seconds}s...",
      "partner_ready_on": "&a{player} is READY",
      "partner_ready_off": "&c{player} is not ready"
    }
  },
  "market": {
    "title": {
      "listings": "&8Marketplace — Auction House",
      "orders": "&8Marketplace — Buy Orders",
      "my_deals": "&8Marketplace — My Deals",
      "mailbox": "&8Marketplace — Mailbox"
    },
    "tab": {
      "listings": "&b&lAuction Listings",
      "orders": "&e&lBuy Orders",
      "my_deals": "&6&lMy Deals",
      "mailbox": "&d&lMailbox &7({count})"
    },
    "btn": {
      "category": "&eCategory: &f{category}",
      "sort": "&eSort: &f{sort}",
      "click_cycle": "&7Click to cycle",
      "search": "&bSearch: &f{query}",
      "search_lore": "&7LMB: Type query  |  RMB: Clear",
      "balance": "&7Balance: &a{balance}",
      "refresh": "&aRefresh"
    },
    "prompt": {
      "search": "&eType a search keyword in chat &7(or '&ccancel&7'):"
    },
    "cat": {
      "all": "All",
      "blocks": "Blocks",
      "combat": "Combat",
      "tools": "Tools",
      "resources": "Resources",
      "food": "Food",
      "misc": "Misc"
    },
    "sort": {
      "newest": "Newest",
      "price_asc": "Lowest Price",
      "price_desc": "Highest Price",
      "ending_soon": "Ending Soon"
    },
    "lore": {
      "id": "&8ID: #{id}",
      "seller": "&7Seller: &f{player}",
      "price": "&7Price: &a{price}",
      "avg_price": "&7Market Avg: &b{price}/ea &8({count} sales)",
      "deal_cheap": "&a▼ Great Deal (-{pct}% below avg)",
      "deal_expensive": "&c▲ Above Market (+{pct}% above avg)",
      "deal_fair": "&e● Fair Market Price",
      "expires": "&7Expires in: &e{time}",
      "lmb_buy": "&a[LMB] Buy Now",
      "rmb_shulker": "&b[RMB] Preview Shulker Contents"
    },
    "offline": {
      "header": "&6While you were offline:",
      "ah": "&7Auction House: &e{count} &7sale(s) for &a{earned}&7!",
      "orders": "&7Buy Orders: &e{count} &7fill(s) (&b{items} &7items in &b/ah mailbox&7)."
    },
    "my": {
      "listing_title": "&b[Auction] &f{item}",
      "order_title": "&e[Order] &f{item}",
      "click_cancel": "&cClick to cancel & reclaim"
    },
    "err": {
      "empty_hand": "&cHold an item in your main hand first.",
      "blacklisted_item": "&cThis item is not allowed on the marketplace.",
      "blacklisted_world": "&cListing items is disabled in this world.",
      "invalid_item": "&cInvalid item identifier.",
      "invalid_price": "&cPrice must be between &e{min} &cand &e{max}&c.",
      "invalid_qty": "&cQuantity must be between &e1 &cand &e{max}&c.",
      "limit_reached": "&cYou reached your active limit of &e{limit}&c.",
      "not_found": "&cThat listing or order no longer exists.",
      "own_deal": "&cYou cannot buy or fill your own listing/order.",
      "not_owner": "&cYou do not own this listing or order."
    }
  },
  "ah": {
    "listed": "&aListed &e{item} &afor &6{price}&a!",
    "listed_fee": "&aListed &e{item} &afor &6{price} &7(listing fee: &e{fee}&7).",
    "bought": "&aPurchased &e{item} &afor &6{price}&a!",
    "bought_mailbox": "&eYour inventory was full — item delivered to your &bMailbox&e.",
    "cancelled": "&eCancelled listing &f{item}&e. Item returned.",
    "err": {
      "already_sold": "&cThat listing was already sold or expired."
    },
    "confirm": {
      "title": "&8Confirm Purchase",
      "price": "&7Total Price: &a{price}"
    },
    "shulker_preview": {
      "title": "&8Shulker Preview: &f{item}"
    },
    "notify": {
      "sold": "&aYour &e{item} &awas bought by &f{buyer} &afor &6{amount}&a!",
      "expired": "&eYour auction listing &f{item} &eexpired and was sent to your &bMailbox&e."
    },
    "history": {
      "header": "&6Recent Auction Sales:",
      "empty": "&7No completed sales recorded yet.",
      "row": "  &7{qty}x &f{item} &8| &e{seller} &7-> &b{buyer} &8| &a{price}"
    },
    "price": {
      "header": "&6Price Check: &f{item}",
      "ah_stats": "&7Auction Avg: &b{avg}/ea &8| &7Min: &a{min} &8| &7Max: &c{max} &8| &7Last: &e{last} &8({count} sales)",
      "ah_none": "&7Auction History: &8No completed sales yet.",
      "ah_active": "&7Active Listings: &e{count} &8| &7Lowest: &a{price} &7({qty}x)",
      "shop_row": "&7Server Shop: &aBuy {buy} &8| &eSell {sell} &7(factor: &f{factor}%&7)"
    },
    "watch": {
      "added": "&aAdded watchlist alert for &f{item} &aat &e<= {price}/ea&a.",
      "updated": "&aUpdated watchlist alert for &f{item} &ato &e<= {price}/ea&a.",
      "removed": "&eRemoved &f{item} &efrom your watchlist.",
      "not_found": "&cItem &f{item} &cis not in your watchlist.",
      "header": "&6Your Auction Watchlist:",
      "empty": "&7Your watchlist is empty. Use &e/ah watch <item> <max_price>&7.",
      "row": "  &f{item} &8— &a<= {price}/ea",
      "alert": "&6[Watchlist] &e{qty}x &f{item} &alisted for &6{price} &7(&a{unit}/ea&7)!",
      "alert_btn": "&b&l[View]"
    }
  },
  "orders": {
    "created": "&aCreated Buy Order &7#{id}&a: &e{qty}x {item} &aat &6{price}/ea &7(escrow: {escrow}, fee: {fee}).",
    "filled_self": "&aSold &e{qty}x {item} &ato Buy Order for &6{amount}&a!",
    "cancelled": "&eCancelled Buy Order for &f{item}&e. Refunded &a{amount}&e.",
    "err": {
      "no_matching_items": "&cNo matching unmodified vanilla items found in your inventory."
    },
    "notify": {
      "filled": "&aYour Buy Order received &e{qty}x {item} &afrom &f{seller} &7(check &b/ah mailbox&7)!",
      "expired": "&eYour Buy Order for &f{item} &eexpired. Refunded &a{amount}&e."
    },
    "gui": {
      "entry_title": "&eBuying &f{item} &7@ &a{price}/ea",
      "buyer": "&7Buyer: &f{player}",
      "unit_price": "&7Unit Price: &a{price}",
      "remaining": "&7Remaining: &e{remaining}&7/&f{total}",
      "escrow": "&7Escrow Locked: &6{amount}",
      "hint_fill": "&a[LMB] &7Sell 1 &8| &a[Shift+LMB] &764 &8| &a[RMB] &7All"
    }
  }
}"#;

/// Встроенный словарь русского языка (`ru_ru`).
pub const RU_RU: &str = r#"{
  "cmd": {
    "root_hint": "&7Используйте &e/exaeconomy help &7для списка всех команд.",
    "reload": {
      "ok": "&aКонфиг, переводы и каталоги магазина ExaEconomy перезагружены!",
      "fail": "&cОшибка перезагрузки: &7{error}"
    },
    "lang": {
      "auto": "&aВключено автоопределение языка.",
      "set": "&aЯзык переключён на &e{locale}&a.",
      "unknown": "&cНеизвестный язык: &e{locale}&c."
    },
    "status": "&7Бэкенд: &e{backend} &8| &7Счетов: &b{accounts} &8| &7Денежная масса: &a{supply} &8| &7Шардов: &f{shards} &8| &7Аудит: &f{audit}",
    "balance": {
      "self": "&7Ваш баланс: &a&l{balance}",
      "other": "&7Баланс &e{player}&7: &a&l{balance}"
    },
    "pay": {
      "sent": "&aВы перевели &e{amount} &aигроку &f{player}&a.",
      "sent_tax": "&aВы перевели &e{amount} &aигроку &f{player} &7(комиссия: &c{tax}&7).",
      "received": "&aВы получили &e{amount} &aот игрока &f{player}&a.",
      "self": "&cНельзя переводить деньги самому себе.",
      "disabled": "&cЭтот игрок отключил входящие переводы.",
      "min_amount": "&cМинимальная сумма перевода: &e{amount}&c.",
      "toggle_on": "&aВходящие переводы &lВКЛЮЧЕНЫ&a.",
      "toggle_off": "&eВходящие переводы &c&lОТКЛЮЧЕНЫ&e.",
      "confirm_prompt": "&eПодтвердите перевод &6{amount} &eигроку &f{player}&e:",
      "confirm_btn": "&a&l[Подтвердить]",
      "no_pending": "&cНет ожидающего подтверждения перевода.",
      "cooldown": "&cПодождите &e{seconds}с &cперед следующим переводом."
    },
    "baltop": {
      "header": "&6Топ богатейших игроков &7(Стр. &e{page}&7/&e{pages}&7) &8• &7Всего: &a{supply}",
      "row": "  &e#{rank} &f{player} &8— &a{balance}",
      "self_rank": "&7Ваше место: &e#{rank} &8— &a{balance}",
      "btn_prev": "&e[<- Назад]",
      "btn_next": "&e[Вперёд ->]",
      "hover_page": "&7Нажмите для перехода на стр. &e{page}",
      "empty": "&7В рейтинге пока нет счетов.",
      "unavailable": "&eТоп балансов недоступен при использовании внешнего бэкенда."
    },
    "tx": {
      "header": "&6Ваши последние операции:",
      "empty": "&7Недавних операций не найдено.",
      "row": "  &8#{id} &e{kind} &7| &a{amount} &7— &f{reason} &8({ago})"
    },
    "cur": {
      "list_header": "&6Ваши балансы по валютам:",
      "list_row": "  &e{id} &7({name}) &8— &a{balance}",
      "bal_self": "&7Ваш баланс &e{currency}&7: &a&l{balance}",
      "bal_other": "&7Баланс &e{player} &7(&e{currency}&7): &a&l{balance}"
    },
    "eco": {
      "give": "&aНачислено &e{amount} &aигроку &f{player} &7(баланс: &a{balance}&7).",
      "giveall_done": "&aНачислено &e{amount} &aигрокам онлайн: &b{count} &7(всего: &6{total}&7).",
      "giveall_received": "&aВы получили &e{amount} &aот администрации сервера!",
      "giveall_empty": "&eСейчас на сервере нет игроков онлайн.",
      "take": "&eСписано &6{amount} &eу игрока &f{player} &7(баланс: &a{balance}&7).",
      "set": "&aБаланс игрока &f{player} &aустановлен на &e{balance}&a.",
      "reset": "&aБаланс игрока &f{player} &aсброшен до &e{balance}&a.",
      "frozen": "&cСчёт игрока &f{player} &cзаморожен.",
      "unfrozen": "&aСчёт игрока &f{player} &aразморожен.",
      "history_header": "&6Последние операции игрока &f{player}&6:",
      "history_empty": "&7Операции не найдены.",
      "rebuilt": "&aИндекс /baltop пересобран (&e{count} &aсчетов).",
      "flushed": "&aКэши счетов, банкнот, сводок и почты сохранены на диск.",
      "prices_reset": "&aДинамические цены магазина сброшены для &e{count} &aпозиций.",
      "treasury": {
        "header": "&6Серверная казна",
        "summary": "&7Баланс: &a&l{balance} &8| &7Собрано налогов: &e{collected} &8| &7Потрачено: &c{spent}",
        "source": "&7Источник &f{source}&7: &e{amount}",
        "deposited": "&aВ казну внесено &e{amount} &7(баланс: &a{balance}&7).",
        "withdrawn": "&eИз казны снято &6{amount} &7(баланс: &a{balance}&7).",
        "payall_done": "&aВыплачено по &e{amount} &aигрокам онлайн (&b{count}&a) из казны &7(всего: &6{total}&7, остаток: &a{balance}&7)."
      },
      "boost": {
        "started": "&aЗапущен глобальный буст продажи в магазине &ex{mult} &aна &b{minutes} мин.&a!",
        "stopped": "&eГлобальный буст продажи в магазине остановлен.",
        "none": "&7Сейчас нет активного буста продажи.",
        "invalid": "&cНекорректный множитель. Введите число от &e1.05 &cдо &e5.0&c."
      },
      "metrics": {
        "header": "&6Метрики экономики и отчёт за 24ч",
        "supply": "&7Денежная масса: &a{supply} &8(&b{accounts} &7счетов)",
        "banknotes": "&7Активные банкноты: &e{count} &8(&a{total}&8)",
        "treasury": "&7Казна сервера: &a{balance} &8(&7всего налогов: &e{collected}&8)",
        "auction": "&7Аукцион: &e{active} &7лотов &8| &724ч: &b{sales} &7сделок, оборот &a{volume}",
        "orders": "&7Заказы на скупку: &e{active} &7открыто &8(&7эскроу: &6{escrow}&8)",
        "top_header": "&6Топ товаров за 24ч:",
        "top_row": "&e#{rank} &f{item} &8— &b{qty} шт. &8| &a{volume}"
      }
    }
  },
  "banknote": {
    "item_title": "&6&lБанкнота &7— &a&l{amount}",
    "item_lore_issuer": "&7Выпустил: &f{player}",
    "item_lore_id": "&8Номер: #{id}",
    "item_lore_hint": "&aПКМ или /redeem чтобы обналичить",
    "issued": "&aВыпущена банкнота &7#{id} &aна сумму &6{amount}&a!",
    "issued_mail": "&eИнвентарь полон! Банкнота &7#{id} &eна &6{amount} &eотправлена на вашу &bПочту&e.",
    "redeemed": "&aОбналичена банкнота на &6{amount} &7(от &f{issuer}&7). Баланс: &a{balance}&a.",
    "redeemed_mail": "&eСчёт временно занят — выплата по банкноте (&6{amount}&e) отправлена на &bПочту&e.",
    "err": {
      "not_a_note": "&cВозьмите действующую банкноту ExaEconomy в основную руку.",
      "busy": "&eЭта банкнота уже обрабатывается.",
      "invalid": "&cЭта банкнота недействительна или уже была обналичена.",
      "range": "&cСумма банкноты должна быть от &e{min} &cдо &e{max}&c."
    }
  },
  "help": {
    "about": "Информация о плагине",
    "lang": "Сменить язык интерфейса",
    "mailbox": "Открыть почту предметов и выплат",
    "reload": "Перезагрузить конфиг, переводы и магазин",
    "status": "Диагностика движка экономики",
    "balance": "Посмотреть баланс или историю операций",
    "pay": "Перевести валюту другому игроку",
    "baltop": "Топ богатейших игроков сервера",
    "transactions": "История ваших последних операций",
    "currencies": "Просмотр и перевод доп. валют",
    "withdraw": "Выпустить физическую банкноту на сумму",
    "redeem": "Обналичить банкноту в основной руке",
    "eco": "Админ: балансы, казна, бусты и метрики",
    "trade": "Безопасный P2P-обмен между игроками",
    "shop": "Открыть серверный магазин и товары дня",
    "sell": "Продать предметы (GUI, рука, весь инвентарь)",
    "ah": "Аукцион, проверка цен и отслеживание (watchlist)",
    "orders": "Биржа заказов на скупку"
  },
  "error": {
    "insufficient_funds": "&cНедостаточно средств! Требуется &e{amount}&c.",
    "account_frozen": "&cЭтот счёт заморожен администратором.",
    "max_balance": "&cОперация превышает максимальный лимит баланса.",
    "invalid_amount": "&cНекорректная сумма.",
    "invalid_number": "&cВведите корректное положительное целое число.",
    "player_not_found": "&cИгрок &e{player} &cне найден.",
    "player_offline": "&cИгрок &e{player} &cне в сети.",
    "unknown_currency": "&cНеизвестная валюта '&e{currency}&c'.",
    "ledger": "&cОшибка экономики: &7{reason}"
  },
  "gui": {
    "back": "&c<- Назад",
    "prev": "&e<- Предыдущая",
    "next": "&eСледующая ->",
    "prev_page": "&e<- Пред. страница",
    "next_page": "&eСлед. страница ->",
    "page_info": "&eСтраница &b{page}&7/&b{pages}",
    "balance_title": "&6Ваш баланс: &a{balance}",
    "confirm": "&a&lПодтвердить",
    "cancel": "&c&lОтмена"
  },
  "mail": {
    "join_notify": "&eНа вашей почте &6{count} &eневостребованных посылок! Откройте &b/ah mailbox&e.",
    "join_btn": "&a&l[Открыть почту]",
    "claimed_item": "&aПолучено &e{count}x {item} &aс почты.",
    "claimed_currency": "&aПолучено &e{amount} &aс почты.",
    "claimed_partial": "&eИнвентарь заполнен! Получено &a{delivered}&e, осталось на почте: &6{remaining}&e.",
    "claimed_all": "&aЗабрано предметов: &e{items}&a, валюты: &e{currency} &7(осталось: {remaining}).",
    "err": {
      "inventory_full": "&cВаш инвентарь полон! Освободите слот, чтобы забрать предмет."
    },
    "gui": {
      "source": "&7Источник: &f{source}",
      "note": "&7Заметка: &e{note}",
      "click_claim": "&aНажмите, чтобы забрать",
      "claim_all": "&a&lЗабрать всё",
      "currency_title": "&6Выплата на почте: &a{amount}"
    },
    "source": {
      "ah_purchase": "Покупка на аукционе",
      "ah_expired": "Истёкший лот",
      "ah_cancelled": "Отменённый лот",
      "order_fill": "Доставка по заказу",
      "order_refund": "Возврат эскроу заказа",
      "trade_return": "Возврат из трейда",
      "shop_overflow": "Доставка из магазина",
      "ipc": "Доставка от плагина",
      "failed_refund": "Резервная выплата",
      "banknote": "Физическая банкнота"
    }
  },
  "shop": {
    "bought": "&aКуплено &e{qty}x {item} &aза &6{price}&a.",
    "bought_overflow": "&eИнвентарь полон — остаток доставлен на вашу &bПочту &7(/ah mailbox)&e.",
    "sold": "&aПродано &e{qty}x {item} &aза &6{amount}&a.",
    "sold_summary": "&aПродано &e{qty} &aпредм. за &6{amount}&a.",
    "sell_all_done": "&aПродано &e{qty} &aпредм. за &6{amount}&a!",
    "not_buyable": "&cЭтот товар недоступен для покупки.",
    "nothing_to_sell": "&eНет подходящих чистых ванильных предметов для продажи.",
    "quota_reached": "&cДостигнут суточный лимит продажи этого товара.",
    "prompt_buy_qty": "&eВведите количество &f{item} &eдля покупки в чат &7(или '&ccancel&7' / '&cотмена&7'):",
    "boost": {
      "bossbar": "&6&lБуст продажи в магазине &ex{mult} &8• &b{time}",
      "started": "&6&lБуст продажи в магазине! &aВсе продажи дают &ex{mult} &aна протяжении &b{time}&a!",
      "ended": "&eГлобальный буст продажи в магазине завершился."
    },
    "err": {
      "category_not_found": "&cКатегория магазина '&e{category}&c' не найдена."
    },
    "gui": {
      "title": "&8Серверный магазин",
      "cat_title": "&8Магазин: &e{category}",
      "cat_items": "&7Товаров: &f{count}",
      "click_open": "&aНажмите, чтобы открыть",
      "daily_deals_btn": "&6&lТовары дня",
      "daily_deals_hint": "&e{count} &7выгодных позиций сегодня — скидки и бонусы к скупке!",
      "daily_deals_title": "&8Магазин: &6Товары дня",
      "lore_daily_deal": "&6★ Товар дня! &a-{discount}% покупка &8| &e+{bonus}% продажа",
      "sell_chest_btn": "&6&lСундук скупки",
      "sell_chest_hint": "&7Сложите предметы для массовой продажи",
      "lore_buy": "&7Покупка: &a{price}",
      "lore_sell": "&7Продажа: &e{price}",
      "lore_quota": "&7Остаток суточной квоты: &b{remaining}&7/&f{limit}",
      "lore_controls": [
        "&8[ЛКМ] &7Купить 1   &8|  [Shift+ЛКМ] &7Купить 64",
        "&8[ПКМ] &7Продать 1  &8|  [Shift+ПКМ] &7Продать всё",
        "&8[СКМ] &7Купить своё количество"
      ]
    },
    "sell_gui": {
      "title": "&8Сундук продажи — положите вещи",
      "confirm": "&a&lПродать всё (&e{amount}&a&l)",
      "items_ready": "&7Подходящих предметов: &f{count}",
      "cancel": "&c&lОтмена и возврат вещей"
    }
  },
  "trade": {
    "toggle_on": "&aВходящие запросы на обмен &lВКЛЮЧЕНЫ&a.",
    "toggle_off": "&eВходящие запросы на обмен &c&lОТКЛЮЧЕНЫ&e.",
    "completed": "&aОбмен с игроком &f{player} &aуспешно завершён!",
    "completed_tax": "&aОбмен с игроком &f{player} &aзавершён! &7(Налог с валюты: &c{tax}&7)",
    "overflow_mailbox": "&eЧасть полученных вещей не поместилась в инвентарь и отправлена на &bПочту&e.",
    "prompt": {
      "money": "&eВведите точную сумму валюты в чат &7({seconds}с, или '&cотмена&7'):"
    },
    "req": {
      "sent": "&aЗапрос на обмен отправлен игроку &f{player} &7({seconds}с).",
      "received": "&eИгрок &f{player} &eпредлагает вам обмен! &7({seconds}с)",
      "btn_accept": "&a&l[Принять]",
      "btn_deny": "&c&l[Отклонить]",
      "denied_self": "&eВы отклонили запрос на обмен от &f{player}&e.",
      "denied_other": "&cИгрок &f{player} &cотклонил ваш запрос на обмен."
    },
    "cancelled": {
      "manual": "&eОбмен отменён. Все предметы возвращены.",
      "closed": "&eОбмен отменён — один из игроков закрыл окно.",
      "disconnect": "&eОбмен отменён — один из игроков вышел с сервера.",
      "damage": "&cОбмен отменён из-за получения урона!",
      "death": "&cОбмен отменён из-за смерти одного из игроков."
    },
    "err": {
      "self": "&cНельзя обмениваться с самим собой.",
      "already_in_trade": "&cВы уже находитесь в активном обмене.",
      "target_busy": "&cИгрок &f{player} &cуже в обмене.",
      "target_disabled": "&cИгрок &f{player} &cотключил запросы на обмен.",
      "already_sent": "&eВы уже отправили запрос игроку &f{player}&e.",
      "no_pending": "&cНет активного запроса на обмен.",
      "different_world": "&cДля обмена игроки должны быть в одном мире.",
      "too_far": "&cИгрок слишком далеко (макс. &e{distance} &cбл.).",
      "offer_full": "&cВаша панель обмена (16 слотов) заполнена.",
      "empty_trade": "&cНельзя подтвердить полностью пустой обмен.",
      "money_failed": "&cОшибка перевода валюты при завершении: &7{reason}"
    },
    "gui": {
      "title": "&8Обмен с &e{player}",
      "money_sub": "&c- {amount}",
      "money_shift_sub": "&7Shift+Клик: &c- {amount}",
      "money_add": "&a+ {amount}",
      "money_shift_add": "&7Shift+Клик: &a+ {amount}",
      "my_money": "&6Ваша ставка: &e{amount}",
      "money_custom": "&bВвести точную сумму",
      "money_custom_lore": "&7Нажмите, чтобы ввести сумму в чат",
      "partner_money": "&6Ставка {player}: &e{amount}",
      "partner_typing": "&eПартнёр вводит сумму в чат...",
      "cancel": "&c&lОтменить обмен",
      "ready_off": "&7Не готов",
      "ready_on": "&a&lГотов!",
      "click_ready": "&aНажмите для подтверждения",
      "click_unready": "&eНажмите, чтобы снять готовность",
      "countdown": "&e&lФиксация через {seconds}с...",
      "partner_ready_on": "&a{player} ГОТОВ",
      "partner_ready_off": "&c{player} не готов"
    }
  },
  "market": {
    "title": {
      "listings": "&8Маркетплейс — Аукцион",
      "orders": "&8Маркетплейс — Заказы на скупку",
      "my_deals": "&8Маркетплейс — Мои сделки",
      "mailbox": "&8Маркетплейс — Почта"
    },
    "tab": {
      "listings": "&b&lЛоты аукциона",
      "orders": "&e&lЗаказы на скупку",
      "my_deals": "&6&lМои сделки",
      "mailbox": "&d&lПочта &7({count})"
    },
    "btn": {
      "category": "&eКатегория: &f{category}",
      "sort": "&eСортировка: &f{sort}",
      "click_cycle": "&7Нажмите для смены",
      "search": "&bПоиск: &f{query}",
      "search_lore": "&7ЛКМ: Ввести запрос  |  ПКМ: Сбросить",
      "balance": "&7Баланс: &a{balance}",
      "refresh": "&aОбновить"
    },
    "prompt": {
      "search": "&eВведите слово для поиска в чат &7(или '&cотмена&7'):"
    },
    "cat": {
      "all": "Все",
      "blocks": "Блоки",
      "combat": "Бой",
      "tools": "Инструменты",
      "resources": "Ресурсы",
      "food": "Еда",
      "misc": "Разное"
    },
    "sort": {
      "newest": "Сначала новые",
      "price_asc": "Сначала дешёвые",
      "price_desc": "Сначала дорогие",
      "ending_soon": "Скоро истекают"
    },
    "lore": {
      "id": "&8ID: #{id}",
      "seller": "&7Продавец: &f{player}",
      "price": "&7Цена: &a{price}",
      "avg_price": "&7Средняя цена: &b{price}/шт &8({count} сд.)",
      "deal_cheap": "&a▼ Выгодно (-{pct}% ниже рынка)",
      "deal_expensive": "&c▲ Дорого (+{pct}% выше рынка)",
      "deal_fair": "&e● Рыночная цена",
      "expires": "&7Истекает через: &e{time}",
      "lmb_buy": "&a[ЛКМ] Купить сейчас",
      "rmb_shulker": "&b[ПКМ] Осмотреть шалкер"
    },
    "offline": {
      "header": "&6Пока вас не было на сервере:",
      "ah": "&7Аукцион: продано лотов &e{count} &7на сумму &a{earned}&7!",
      "orders": "&7Заказы на скупку: закрыто &e{count} &7(&b{items} шт. &7в &b/ah mailbox&7)."
    },
    "my": {
      "listing_title": "&b[Аукцион] &f{item}",
      "order_title": "&e[Заказ] &f{item}",
      "click_cancel": "&cНажмите, чтобы отменить и вернуть"
    },
    "err": {
      "empty_hand": "&cВозьмите предмет в основную руку.",
      "blacklisted_item": "&cЭтот предмет запрещён на маркетплейсе.",
      "blacklisted_world": "&cВыставление лотов запрещено в этом мире.",
      "invalid_item": "&cНекорректный ID предмета.",
      "invalid_price": "&cЦена должна быть от &e{min} &cдо &e{max}&c.",
      "invalid_qty": "&cКоличество должно быть от &e1 &cдо &e{max}&c.",
      "limit_reached": "&cВы достигли лимита активных слотов (&e{limit}&c).",
      "not_found": "&cЛот или заказ больше не существует.",
      "own_deal": "&cНельзя выкупать или закрывать собственные сделки.",
      "not_owner": "&cВы не являетесь владельцем этой сделки."
    }
  },
  "ah": {
    "listed": "&aЛот &e{item} &aвыставлен за &6{price}&a!",
    "listed_fee": "&aЛот &e{item} &aвыставлен за &6{price} &7(комиссия: &e{fee}&7).",
    "bought": "&aВы купили &e{item} &aза &6{price}&a!",
    "bought_mailbox": "&eИнвентарь полон — предмет доставлен на вашу &bПочту&e.",
    "cancelled": "&eЛот &f{item} &eснят с продажи и возвращён.",
    "err": {
      "already_sold": "&cЭтот лот уже выкуплен или истёк."
    },
    "confirm": {
      "title": "&8Подтверждение покупки",
      "price": "&7Цена выкупа: &a{price}"
    },
    "shulker_preview": {
      "title": "&8Содержимое шалкера: &f{item}"
    },
    "notify": {
      "sold": "&aВаш лот &e{item} &aкупил &f{buyer} &aза &6{amount}&a!",
      "expired": "&eСрок лота &f{item} &eистёк — предмет отправлен на вашу &bПочту&e."
    },
    "history": {
      "header": "&6Последние сделки аукциона:",
      "empty": "&7Завершённых сделок пока нет.",
      "row": "  &7{qty}x &f{item} &8| &e{seller} &7-> &b{buyer} &8| &a{price}"
    },
    "price": {
      "header": "&6Аналитика цены: &f{item}",
      "ah_stats": "&7Средняя на АХ: &b{avg}/шт &8| &7Мин: &a{min} &8| &7Макс: &c{max} &8| &7Посл.: &e{last} &8({count} сд.)",
      "ah_none": "&7История АХ: &8Завершённых сделок пока нет.",
      "ah_active": "&7Активных лотов: &e{count} &8| &7Мин. цена: &a{price} &7({qty} шт.)",
      "shop_row": "&7Магазин: &aПокупка {buy} &8| &eПродажа {sell} &7(коэфф.: &f{factor}%&7)"
    },
    "watch": {
      "added": "&aДобавлено отслеживание &f{item} &aпо цене &e<= {price}/шт&a.",
      "updated": "&aОбновлено отслеживание &f{item} &aдо &e<= {price}/шт&a.",
      "removed": "&eПредмет &f{item} &eудалён из списка отслеживания.",
      "not_found": "&cПредмет &f{item} &cне найден в вашем списке отслеживания.",
      "header": "&6Ваш список отслеживания (Watchlist):",
      "empty": "&7Список пуст. Добавьте: &e/ah watch <предмет> <макс_цена>&7.",
      "row": "  &f{item} &8— &a<= {price}/шт",
      "alert": "&6[Watchlist] &e{qty}x &f{item} &aвыставлен за &6{price} &7(&a{unit}/шт&7)!",
      "alert_btn": "&b&l[Найти]"
    }
  },
  "orders": {
    "created": "&aСоздан заказ &7#{id}&a: &e{qty}x {item} &aпо &6{price}/шт &7(эскроу: {escrow}, комиссия: {fee}).",
    "filled_self": "&aПродано &e{qty}x {item} &aпо заказу за &6{amount}&a!",
    "cancelled": "&eЗаказ на &f{item} &eотменён. Возвращено &a{amount}&e.",
    "err": {
      "no_matching_items": "&cВ инвентаре нет подходящих чистых ванильных предметов."
    },
    "notify": {
      "filled": "&aПо вашему заказу доставлено &e{qty}x {item} &aот &f{seller} &7(заберите в &b/ah mailbox&7)!",
      "expired": "&eСрок заказа на &f{item} &eистёк. Возвращено &a{amount}&e."
    },
    "gui": {
      "entry_title": "&eСкупка &f{item} &7по &a{price}/шт",
      "buyer": "&7Покупатель: &f{player}",
      "unit_price": "&7Цена за шт.: &a{price}",
      "remaining": "&7Осталось: &e{remaining}&7/&f{total}",
      "escrow": "&7В эскроу: &6{amount}",
      "hint_fill": "&a[ЛКМ] &7Продать 1 &8| &a[Shift+ЛКМ] &764 &8| &a[ПКМ] &7Всё"
    }
  }
}"#;
