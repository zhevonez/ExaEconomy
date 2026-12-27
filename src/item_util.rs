//! Локальные утилиты работы с `ItemSnapshot` и `PlayerInventory` поверх публичного NBT API `exa-core` v0.5.0.
//!
//! Держим их внутри `ExaEconomy`, чтобы плагин собирался автономно поверх базового `exa-core` v0.5.0
//! без обязательной правки корневой библиотеки.

use exa_core::prelude::*;
use pumpkin_plugin_api::inventory::PlayerInventory;

use crate::config::matches_item_patterns;

/// Нормализует ключ предмета в формат `minecraft:<lower>` (если namespace не указан).
#[must_use]
pub fn normalize_item_key(raw: &str) -> String {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.contains(':') {
        trimmed
    } else {
        format!("minecraft:{trimmed}")
    }
}

/// Убирает префикс `minecraft:` для лаконичного отображения ключа предмета.
#[must_use]
pub fn short_item_key(raw: &str) -> &str {
    let trimmed = raw.trim();
    trimmed.strip_prefix("minecraft:").unwrap_or(trimmed)
}

/// Проверяет, попадает ли сам предмет или **любой** вложенный предмет внутри контейнера/шалкера
/// (рекурсивно до глубины 4) под паттерны `blacklisted_items`.
#[must_use]
pub fn snapshot_contains_blacklisted(snap: &ItemSnapshot, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return false;
    }
    if let Some(key) = snap.normalized_item_id()
        && matches_item_patterns(&key, patterns)
    {
        return true;
    }

    let mut stack: Vec<(SerializableNbtTree, u8)> = vec![(snap.nbt.clone(), 0)];
    while let Some((tree, depth)) = stack.pop() {
        if depth >= 4 {
            continue;
        }
        for child_nbt in extract_container_slots(&tree, 27).into_iter().flatten() {
            let child_snap = ItemSnapshot { nbt: child_nbt };
            if let Some(child_key) = child_snap.normalized_item_id()
                && matches_item_patterns(&child_key, patterns)
            {
                return true;
            }
            stack.push((child_snap.nbt, depth + 1));
        }
    }
    false
}

/// Выдаёт `ItemSnapshot` в инвентарь игрока без выбрасывания на землю.
/// Если предмет не поместился целиком, возвращает остаток в виде `Some(ItemSnapshot)`
/// для безопасной отправки в `Mailbox`.
pub async fn give_snapshot_or_overflow(
    player_inv: &PlayerInventory,
    snap: &ItemSnapshot,
) -> ExaResult<Option<ItemSnapshot>> {
    let Some(stack) = snap.to_stack() else {
        return Ok(Some(snap.clone()));
    };
    let Some(leftover) = player_inv.give_item(stack, false).await else {
        return Ok(None);
    };
    match ItemSnapshot::from_stack(&leftover).await? {
        Some(left_snap) => Ok(Some(left_snap)),
        None => Ok(Some(snap.clone())),
    }
}

/// Подсчитывает количество строго ванильных (без износа и кастомного NBT) предметов `item_id`
/// в 36 основных слотах инвентаря игрока.
#[allow(dead_code)]
pub async fn count_vanilla_items(player_inv: &PlayerInventory, item_id: &str) -> ExaResult<u32> {
    let target = normalize_item_key(item_id);
    if target.is_empty() {
        return Ok(0);
    }
    let slots = player_inv.get_storage_contents();
    let mut total: u32 = 0;
    for slot in slots {
        let Some(stack) = slot else {
            continue;
        };
        let Some(snap) = ItemSnapshot::from_stack(&stack).await? else {
            continue;
        };
        if snap.is_vanilla_unmodified() && snap.normalized_item_id().as_deref() == Some(&target) {
            total = total.saturating_add(snap.count());
        }
    }
    Ok(total)
}

/// Изымает до `max_amount` строго ванильных предметов `item_id` из 36 основных слотов игрока
/// и возвращает **фактически изъятое** количество (с защитой от TOCTOU-подмены/выброса).
pub async fn take_vanilla_items(
    player_inv: &PlayerInventory,
    item_id: &str,
    max_amount: u32,
) -> ExaResult<u32> {
    let target = normalize_item_key(item_id);
    if target.is_empty() || max_amount == 0 {
        return Ok(0);
    }

    let inv = player_inv.as_inventory();
    let slot_count = inv.get_storage_contents().len().min(36) as u32;
    let mut taken: u32 = 0;

    for idx in 0..slot_count {
        if taken >= max_amount {
            break;
        }
        let Some(stack) = inv.get_item(idx) else {
            continue;
        };
        let Some(snap) = ItemSnapshot::from_stack(&stack).await? else {
            continue;
        };
        if !snap.is_vanilla_unmodified() || snap.normalized_item_id().as_deref() != Some(&target) {
            continue;
        }

        // Атомарно забираем слот и повторно верифицируем фактически изъятый предмет.
        let Some(removed_stack) = inv.remove_item(idx).await else {
            continue;
        };
        let Some(removed_snap) = ItemSnapshot::from_stack(&removed_stack).await? else {
            inv.set_item(idx, Some(removed_stack)).await;
            continue;
        };
        if !removed_snap.is_vanilla_unmodified()
            || removed_snap.normalized_item_id().as_deref() != Some(&target)
        {
            // Игрок успел подменить слот во время await — возвращаем предмет нетронутым.
            inv.set_item(idx, Some(removed_stack)).await;
            continue;
        }

        let have = removed_snap.count();
        let need = max_amount - taken;
        if have <= need {
            taken = taken.saturating_add(have);
        } else {
            let leftover_cnt = (have - need).min(u32::from(u8::MAX)) as u8;
            let updated = removed_snap.with_count(leftover_cnt);
            if let Some(updated_stack) = updated.to_stack() {
                inv.set_item(idx, Some(updated_stack)).await;
                taken = taken.saturating_add(need);
            } else {
                inv.set_item(idx, Some(removed_stack)).await;
            }
        }
    }

    if taken > 0 {
        player_inv.sync();
    }
    Ok(taken)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vanilla_validation_and_key_helpers() {
        let plain = ItemSnapshot {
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
                    SerializableNbtTag::Int(16),
                ],
            },
        };

        assert_eq!(plain.item_id(), Some("minecraft:diamond"));
        assert_eq!(plain.count(), 16);
        assert!(plain.is_vanilla_unmodified());
        assert_eq!(plain.with_count(5).count(), 5);
        assert_eq!(normalize_item_key("DIAMOND"), "minecraft:diamond");
        assert_eq!(short_item_key("minecraft:diamond"), "diamond");

        let damaged = ItemSnapshot {
            nbt: SerializableNbtTree {
                root: 0,
                tags: vec![
                    SerializableNbtTag::Compound(vec![
                        SerializableNbtEntry {
                            key: "id".to_owned(),
                            value: 1,
                        },
                        SerializableNbtEntry {
                            key: "components".to_owned(),
                            value: 2,
                        },
                    ]),
                    SerializableNbtTag::StringTag("minecraft:diamond_pickaxe".to_owned()),
                    SerializableNbtTag::Compound(vec![SerializableNbtEntry {
                        key: "minecraft:damage".to_owned(),
                        value: 3,
                    }]),
                    SerializableNbtTag::Int(42),
                ],
            },
        };
        assert!(damaged.has_damage());
        assert!(damaged.has_custom_components());
        assert!(!damaged.is_vanilla_unmodified());

        // Шалкер с запрещённым bedrock внутри должен блокироваться.
        let shulker_with_bedrock = ItemSnapshot {
            nbt: SerializableNbtTree {
                root: 0,
                tags: vec![
                    SerializableNbtTag::Compound(vec![
                        SerializableNbtEntry {
                            key: "id".to_owned(),
                            value: 1,
                        },
                        SerializableNbtEntry {
                            key: "components".to_owned(),
                            value: 2,
                        },
                    ]),
                    SerializableNbtTag::StringTag("minecraft:shulker_box".to_owned()),
                    SerializableNbtTag::Compound(vec![SerializableNbtEntry {
                        key: "minecraft:container".to_owned(),
                        value: 3,
                    }]),
                    SerializableNbtTag::ListTag(vec![4]),
                    SerializableNbtTag::Compound(vec![
                        SerializableNbtEntry {
                            key: "slot".to_owned(),
                            value: 5,
                        },
                        SerializableNbtEntry {
                            key: "item".to_owned(),
                            value: 6,
                        },
                    ]),
                    SerializableNbtTag::Int(0),
                    SerializableNbtTag::Compound(vec![SerializableNbtEntry {
                        key: "id".to_owned(),
                        value: 7,
                    }]),
                    SerializableNbtTag::StringTag("minecraft:bedrock".to_owned()),
                ],
            },
        };
        let blacklist = vec!["bedrock".to_owned(), "barrier".to_owned()];
        assert!(snapshot_contains_blacklisted(&shulker_with_bedrock, &blacklist));
        assert!(!snapshot_contains_blacklisted(&plain, &blacklist));
    }
}
