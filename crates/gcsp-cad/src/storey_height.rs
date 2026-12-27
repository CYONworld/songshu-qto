//! 层高表文字提取（beta.27）：从图纸文字中按阅读顺序挑出与
//! 层高/标高相关的文字，供 app 喂给 gcsp-core 的
//! `parse_storey_height_table` 预填分幅层高/工程参数「层高」。
//! cad 不依赖 core，故此处只做文字提取与排序，解析口径在 core
//! 一处（同门窗表 `parse_door_window_schedule` 的分工）。
//!
//! 注意：层高表常在设计说明/剖面幅，不在平面幅内——预填时应
//! 对整图提取（`scope=None`），不要只裁平面幅。

use crate::sheet_scope::SheetScope;
use crate::{CadDocument, geometry::doc_scale};

/// 提取整图层高相关文字（阅读顺序：自上而下、同行自左而右）。
pub fn storey_height_texts(doc: &CadDocument) -> Vec<String> {
    storey_height_texts_in_scope(doc, None)
}

/// 提取指定分幅内（或整图，`scope=None`）层高相关文字。
///
/// 保留：含「层高/标高/楼层/层号」的文字、楼层标签式文字
/// （含「层」且短）、纯数值单元格（层高表拆分单元格的
/// 标高/层高格）。其余文字不返回，避免 core 解析时表头
/// 上下文被无关文字冲掉。
pub fn storey_height_texts_in_scope(doc: &CadDocument, scope: Option<&SheetScope>) -> Vec<String> {
    let scale = doc_scale(doc);
    let mut items: Vec<(&str, f64, f64)> = doc
        .text_items
        .iter()
        .filter(|t| scope.is_none_or(|s| s.contains(t.x, t.y)))
        .filter(|t| is_storey_relevant(&t.text))
        .map(|t| (t.text.trim(), t.x, t.y))
        .filter(|(text, _, _)| !text.is_empty())
        .collect();
    // 阅读顺序：y 大在前；同行（y 差 ≤0.25m）按 x 升序。
    // 先按 y 降序粗排，再分行聚类、行内按 x 排，容表格单元格
    // 基线微差导致的串行。
    items.sort_by(|a, b| {
        b.2.partial_cmp(&a.2)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
    });
    let row_tol_raw = if scale > 0.0 { 0.25 / scale } else { 250.0 };
    let mut out: Vec<String> = Vec::new();
    let mut row: Vec<(&str, f64, f64)> = Vec::new();
    let mut row_y: Option<f64> = None;
    let flush = |row: &mut Vec<(&str, f64, f64)>, out: &mut Vec<String>| {
        row.sort_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal));
        out.extend(row.drain(..).map(|(text, _, _)| text.to_string()));
    };
    for item in items {
        match row_y {
            Some(y) if (y - item.2).abs() <= row_tol_raw => row.push(item),
            _ => {
                flush(&mut row, &mut out);
                row_y = Some(item.2);
                row.push(item);
            }
        }
    }
    flush(&mut row, &mut out);
    out
}

fn is_storey_relevant(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    if t.contains("层高") || t.contains("标高") || t.contains("楼层") || t.contains("层号")
    {
        return true;
    }
    // 楼层标签格：「六层」「地下一层」「6F」（短文本）
    if t.chars().count() <= 8
        && (t.contains('层')
            || t.to_ascii_uppercase().ends_with('F')
                && t.chars().next().is_some_and(|c| c.is_ascii_digit()))
    {
        return true;
    }
    // 纯数值单元格：23.400 / ±0.000 / 5.500。只收带小数点的
    // 数（标高/层高表常规三位小数），整数尺寸标注（3600 等）
    // 不混入冲掉表头上下文
    let core = t.trim_start_matches('±').trim_start_matches(['+', '-']);
    core.contains('.')
        && core.chars().all(|c| c.is_ascii_digit() || c == '.')
        && core.chars().any(|c| c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CadTextItem, ImportDiagnostics, LayerStat};
    use std::collections::BTreeMap;

    fn doc_with_texts(texts: Vec<(&str, f64, f64)>) -> CadDocument {
        CadDocument {
            display_name: "test".into(),
            source_sha256: String::new(),
            primitives: Vec::new(),
            layers: BTreeMap::<String, LayerStat>::new(),
            bounds: (0.0, 0.0, 40000.0, 20000.0),
            view_bounds: None,
            raw_entity_count: 0,
            diagnostics: ImportDiagnostics::default(),
            note: String::new(),
            scale: 0.001,
            unit_source: Default::default(),
            unit_label: "mm".into(),
            insunits_code: None,
            block_instances: Vec::new(),
            text_items: texts
                .into_iter()
                .map(|(text, x, y)| CadTextItem {
                    layer: "TEXT".into(),
                    text: text.into(),
                    x,
                    y,
                    block_instance: None,
                })
                .collect(),
            underlay: None,
        }
    }

    #[test]
    fn extracts_table_cells_in_reading_order() {
        // 层高表拆分单元格（乱序存入）：按行自上而下、行内自左而右，
        // 无关文字（房名/尺寸说明）不混入
        let doc = doc_with_texts(vec![
            ("5.500", 6000.0, 8000.0),
            ("客厅", 1000.0, 1000.0),
            ("六层", 1000.0, 8000.0),
            ("层高表", 1000.0, 9000.0),
            ("23.400", 3000.0, 8000.0),
            ("墙体做法见设计说明", 1000.0, 500.0),
            ("六至十一层层高5.5m", 1000.0, 7000.0),
        ]);
        let texts = storey_height_texts(&doc);
        assert_eq!(
            texts,
            ["层高表", "六层", "23.400", "5.500", "六至十一层层高5.5m"]
        );
        // 分幅过滤：只取幅内
        let scope = SheetScope::manual("幅".into(), (0.0, 7500.0, 10000.0, 10000.0));
        assert_eq!(
            storey_height_texts_in_scope(&doc, Some(&scope)),
            ["层高表", "六层", "23.400", "5.500"]
        );
    }
}
