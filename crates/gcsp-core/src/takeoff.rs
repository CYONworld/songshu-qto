//! 图纸取量的公式模板与“自动生成行”合并规则。
//! 原则：图纸里量不出来的参数一律写成 `待填_xxx` 变量，公式引擎会报未定义，
//! 该行不参与合计；不使用任何默认墙高、墙厚、柱高或门窗尺寸。

use crate::{CalcRow, RowKind};
use std::collections::HashSet;

pub const WALL_VOLUME: &str = "待填_墙中线长*待填_墙高*待填_墙厚";
pub const WALL_PLASTER: &str = "待填_墙中线长*待填_墙高*2[双面]";
pub const BEAM_VOLUME: &str = "待填_梁长*待填_梁宽*待填_梁高";

pub fn column_volume(area_id: &str) -> String { format!("{area_id}[柱截面合计]*待填_柱高") }
pub fn column_formwork(peri_id: &str) -> String { format!("{peri_id}[柱周长合计]*待填_柱高") }
pub fn room_skirting(peri_id: &str) -> String { format!("({peri_id}[周长]-待填_门洞总宽)*待填_踢脚高") }
pub fn room_paint(peri_id: &str) -> String { format!("{peri_id}[周长]*待填_净高-待填_门窗面积") }

/// FNV-1a：跨版本稳定，只用于判断内容是否被改过
fn fingerprint(r: &CalcRow) -> String {
    let specialty = r.specialty.label();
    let mut h = 0xcbf29ce484222325u64;
    for part in [&r.name, &r.var_name, &r.formula, &r.count_expr, &r.unit, &r.note] {
        for b in part.bytes().chain([0]) { h = (h ^ b as u64).wrapping_mul(0x100000001b3); }
    }
    for b in specialty.bytes() { h = (h ^ b as u64).wrapping_mul(0x100000001b3); }
    format!("{h:016x}")
}

/// 给自动生成的行打上稳定键和指纹。键形如 `gen:D01:root:Wall:volume`
pub fn stamp(row: &mut CalcRow, key: String) {
    row.gen_key = Some(key);
    row.gen_hash = Some(fingerprint(row));
}

pub fn is_edited(row: &CalcRow) -> bool {
    row.manual_override || row.gen_hash.as_deref() != Some(fingerprint(row).as_str())
}

/// 旧版本生成的行没有指纹，无法判断是否手改过
pub fn has_legacy_rows(rows: &[CalcRow], mark: &str) -> bool {
    rows.iter().any(|r| r.gen_key.is_none() && r.note.contains(mark))
}

#[derive(Debug, Default, PartialEq)]
pub struct MergeReport { pub added: usize, pub updated: usize, pub removed: usize, pub kept_edited: usize }

fn branch_end(rows: &[CalcRow], at: usize) -> usize {
    let level = rows[at].level;
    rows[at + 1..].iter().position(|r| r.level <= level).map_or(rows.len(), |p| at + 1 + p)
}

/// 把新生成的行合并进计算书。只处理 `root_key` 名下的行（即同一张图纸）：
/// 未改过的更新或移除，改过的原样保留且不再重复生成，用户自建行不动。
pub fn merge_generated(rows: &mut Vec<CalcRow>, new: Vec<CalcRow>, root_key: &str) -> MergeReport {
    let mut rep = MergeReport::default();
    let prefix = format!("{root_key}:");
    let ours = |k: &str| k == root_key || k.starts_with(&prefix);
    let mut present: HashSet<String> = HashSet::new();
    let mut stale: HashSet<String> = HashSet::new();

    for row in rows.iter_mut() {
        let Some(key) = row.gen_key.clone().filter(|k| ours(k)) else { continue };
        present.insert(key.clone());
        let fresh = new.iter().find(|n| n.gen_key.as_deref() == Some(key.as_str()));
        if is_edited(row) {
            if row.kind == RowKind::Item { rep.kept_edited += 1; }
        } else if let Some(n) = fresh {
            if row.gen_hash != n.gen_hash && row.kind == RowKind::Item { rep.updated += 1; }
            let (level, collapsed) = (row.level, row.collapsed);
            *row = n.clone();
            row.level = level;
            row.collapsed = collapsed;
        } else {
            stale.insert(key);
        }
    }

    for n in new {
        let Some(key) = n.gen_key.clone() else { continue };
        if present.contains(&key) { continue; }
        let parent = key.rsplit_once(':').map(|(p, _)| p.to_string()).unwrap_or_default();
        let at = rows.iter().position(|r| r.gen_key.as_deref() == Some(parent.as_str()))
            .map_or(rows.len(), |i| branch_end(rows, i));
        if n.kind == RowKind::Item { rep.added += 1; }
        rows.insert(at, n);
    }

    // 从后往前删：分组只有在没有任何子行时才删，避免丢掉用户放在组里的行
    for i in (0..rows.len()).rev() {
        if !rows[i].gen_key.as_ref().is_some_and(|k| stale.contains(k)) { continue; }
        if rows[i].kind == RowKind::Group && branch_end(rows, i) > i + 1 { continue; }
        if rows[i].kind == RowKind::Item { rep.removed += 1; }
        rows.remove(i);
    }
    rep
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{evaluate_tree, ProjectDoc, Specialty};

    fn item(key: &str, formula: &str) -> CalcRow {
        let mut r = CalcRow::item(2, Specialty::Civil, "", key, formula, "1", "m³", "");
        stamp(&mut r, key.into());
        r
    }
    fn group(level: u8, key: &str) -> CalcRow {
        let mut r = CalcRow::group(level, Specialty::Civil, key);
        stamp(&mut r, key.into());
        r
    }
    fn batch(items: &[(&str, &str)]) -> Vec<CalcRow> {
        let mut v = vec![group(0, "gen:D01:root"), group(1, "gen:D01:root:Wall")];
        v.extend(items.iter().map(|(k, f)| item(&format!("gen:D01:root:Wall:{k}"), f)));
        v
    }
    fn eval_one(formula: &str) -> Result<f64, String> {
        let mut doc = ProjectDoc::default();
        doc.rows = vec![item("k", formula)];
        evaluate_tree(&doc)[0].subtotal.clone()
    }

    #[test]
    fn templates_refuse_to_compute_until_filled() {
        for f in [WALL_VOLUME.to_string(), WALL_PLASTER.into(), BEAM_VOLUME.into()] {
            assert!(eval_one(&f).unwrap_err().contains("待填_"), "{f}");
        }
        let filled = WALL_VOLUME.replace("待填_墙中线长", "4.8").replace("待填_墙高", "3.3").replace("待填_墙厚", "0.2");
        assert_eq!(eval_one(&filled).unwrap(), 3.168);
    }

    #[test]
    fn room_templates_have_no_invented_openings() {
        for f in [room_skirting("P"), room_paint("P")] {
            assert!(!f.contains("0.9") && !f.contains("1.8") && !f.contains("2.8"), "{f}");
            assert!(f.contains("待填_"));
        }
        // 解析必须成功，缺的只是变量
        let f = room_paint("10").replace("待填_净高", "3").replace("待填_门窗面积", "0");
        assert_eq!(eval_one(&f).unwrap(), 30.0);
    }

    #[test]
    fn regenerate_keeps_edited_rows_without_duplicating() {
        let mut rows = vec![];
        merge_generated(&mut rows, batch(&[("a", "1"), ("b", "2")]), "gen:D01:root");
        rows[2].formula = "99".into();
        rows.push(CalcRow::item(2, Specialty::Civil, "", "自建行", "5", "1", "m", ""));
        let rep = merge_generated(&mut rows, batch(&[("a", "10"), ("b", "20")]), "gen:D01:root");
        assert_eq!(rep, MergeReport { added: 0, updated: 1, removed: 0, kept_edited: 1 });
        let f: Vec<&str> = rows.iter().filter(|r| r.kind == RowKind::Item).map(|r| r.formula.as_str()).collect();
        assert_eq!(f, ["99", "20", "5"]);
    }

    #[test]
    fn stale_rows_removed_new_rows_join_their_group_other_drawings_untouched() {
        let mut rows = vec![];
        merge_generated(&mut rows, batch(&[("a", "1")]), "gen:D01:root");
        rows.push(group(0, "gen:D02:root"));
        let rep = merge_generated(&mut rows, batch(&[("c", "3")]), "gen:D01:root");
        assert_eq!((rep.added, rep.removed), (1, 1));
        let keys: Vec<&str> = rows.iter().filter_map(|r| r.gen_key.as_deref()).collect();
        assert_eq!(keys, ["gen:D01:root", "gen:D01:root:Wall", "gen:D01:root:Wall:c", "gen:D02:root"]);
    }

    #[test]
    fn survives_save_reload_and_detects_legacy() {
        let row = item("k", "1");
        let back: CalcRow = serde_json::from_str(&serde_json::to_string(&row).unwrap()).unwrap();
        assert!(!is_edited(&back));
        let mut old = CalcRow::item(2, Specialty::Civil, "", "n", "1*2.8", "1", "m", "[自动生成] x");
        assert!(has_legacy_rows(std::slice::from_ref(&old), "[自动生成]"));
        old.note.clear();
        assert!(!has_legacy_rows(&[old], "[自动生成]"));
    }
}
