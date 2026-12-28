//! beta.35 A8 构造柱标注解析：图纸文字中的 GZ 编号标注
//! （GZ1/GZ2…）按编号计数。真图第 1 幅约 100 处 GZ 标注，
//! 此前未计入混凝土、也未从砌体扣除。
//!
//! 口径：只认独立编号标注——文字清理后整串或首段为
//! `GZ`+可选分隔+数字（如 `GZ1`、`GZ-2`、`GZ 3`），或
//! `构造柱GZ1` 式短标注；说明句中顺带提及（如
//! 「构造柱GZ1做法见详图」长句）不计，避免把设计说明
//! 当成一根柱。同编号同位置（块展开/重复文字）按
//! 0.3m 内去重，只计一根。

use crate::CadTextItem;
use std::collections::BTreeMap;

/// 一处构造柱标注（图纸原始坐标）。
#[derive(Debug, Clone, PartialEq)]
pub struct TieColumnLabel {
    /// 归一编号（如 `GZ1`；无数字时 `GZ`）
    pub code: String,
    pub x: f64,
    pub y: f64,
    pub layer: String,
}

/// 从一条文字提取构造柱编号；非独立标注返回 None。
pub fn parse_tie_column_code(text: &str) -> Option<String> {
    // 去 MTEXT 残留花括号/空白，全角转半角字母数字
    let cleaned: String = text
        .chars()
        .filter(|c| !matches!(c, '{' | '}' | ' ' | '\t' | '\u{3000}'))
        .map(|c| match c {
            'Ｇ' | 'ｇ' => 'G',
            'Ｚ' | 'ｚ' => 'Z',
            '０'..='９' => char::from_u32(c as u32 - '０' as u32 + '0' as u32).unwrap_or(c),
            _ => c.to_ascii_uppercase(),
        })
        .collect();
    let rest = cleaned.strip_prefix("构造柱").unwrap_or(&cleaned);
    let rest = rest.strip_prefix("GZ")?;
    let rest = rest.strip_prefix(['-', '_']).unwrap_or(rest);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    let tail = &rest[digits.len()..];
    // 编号后只允许空、括号截面注记或「构造柱」后缀；
    // 跟着长句说明的不算独立标注
    let tail_ok = tail.is_empty()
        || tail == "构造柱"
        || (tail.starts_with(['(', '（']) && tail.chars().count() <= 12);
    if !tail_ok {
        return None;
    }
    Some(format!("GZ{digits}"))
}

/// 扫描文字标注，按编号分组计数（同编号 0.3m 内同位去重）。
/// `scale` 为原始坐标→米换算（cad_scale_len 口径）。
/// 返回 (编号, 处数, 标注位置列表) 按编号排序。
pub fn count_tie_column_labels(
    texts: &[CadTextItem],
    scale: f64,
) -> Vec<(String, Vec<TieColumnLabel>)> {
    let dedup_raw = if scale > 0.0 { 0.3 / scale } else { 0.0 };
    let mut by_code: BTreeMap<String, Vec<TieColumnLabel>> = BTreeMap::new();
    for t in texts {
        let Some(code) = parse_tie_column_code(&t.text) else {
            continue;
        };
        let list = by_code.entry(code.clone()).or_default();
        if dedup_raw > 0.0
            && list
                .iter()
                .any(|l| (l.x - t.x).abs() <= dedup_raw && (l.y - t.y).abs() <= dedup_raw)
        {
            continue;
        }
        list.push(TieColumnLabel {
            code,
            x: t.x,
            y: t.y,
            layer: t.layer.clone(),
        });
    }
    by_code.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str, x: f64, y: f64) -> CadTextItem {
        CadTextItem {
            layer: "标注".into(),
            text: s.into(),
            x,
            y,
            block_instance: None,
        }
    }

    #[test]
    fn parse_codes() {
        assert_eq!(parse_tie_column_code("GZ1").as_deref(), Some("GZ1"));
        assert_eq!(parse_tie_column_code("gz-2").as_deref(), Some("GZ2"));
        assert_eq!(parse_tie_column_code("构造柱GZ3").as_deref(), Some("GZ3"));
        assert_eq!(parse_tie_column_code("GZ").as_deref(), Some("GZ"));
        assert_eq!(
            parse_tie_column_code("GZ1(240x240)").as_deref(),
            Some("GZ1")
        );
        // 说明句/其他编号不计
        assert_eq!(parse_tie_column_code("构造柱GZ1做法见结构说明"), None);
        assert_eq!(parse_tie_column_code("KZ1"), None);
        assert_eq!(parse_tie_column_code("GBZ1"), None);
        assert_eq!(parse_tie_column_code("墙长GZ1处加柱"), None);
    }

    #[test]
    fn count_dedups_same_spot() {
        let texts = vec![
            text("GZ1", 0.0, 0.0),
            text("GZ1", 100.0, 50.0), // 同位重复（mm 坐标，0.1m 内）
            text("GZ1", 5000.0, 0.0),
            text("GZ2", 9000.0, 0.0),
            text("构造柱GZ1做法见详图", 20000.0, 0.0),
        ];
        let groups = count_tie_column_labels(&texts, 0.001);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].0, "GZ1");
        assert_eq!(groups[0].1.len(), 2);
        assert_eq!(groups[1].1.len(), 1);
    }
}
