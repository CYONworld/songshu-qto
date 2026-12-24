//! 工程量汇总聚合（beta.5）：按楼层 / 专业 / 清单项聚合计算行工程量。
//!
//! 只统计明细行（Item）求值成功的工程量；不同单位永不相加（键中含单位）。
//! 楼层取值顺序：行 `floor` 字段 → 来源量测所属图纸的 `floor` →「未分楼层」。

use crate::{evaluate_tree, ProjectDoc, RowKind, Specialty};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// 未标注楼层时的占位名。
pub const UNASSIGNED_FLOOR: &str = "未分楼层";

/// 聚合维度。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum SummaryDimension {
    /// 按楼层（+单位）
    Floor,
    /// 按专业（+单位）
    Specialty,
    /// 按清单项：项目编码 + 名称 + 特征 + 单位（清单 sheet 数据来源）
    ListItem,
    /// 按楼层 + 专业（+单位）
    FloorSpecialty,
    /// 按楼层 + 清单项
    FloorListItem,
}

impl SummaryDimension {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Floor => "按楼层",
            Self::Specialty => "按专业",
            Self::ListItem => "按清单项",
            Self::FloorSpecialty => "按楼层+专业",
            Self::FloorListItem => "按楼层+清单项",
        }
    }
}

/// 一条聚合结果。未参与聚合的键字段为空串。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SummaryEntry {
    pub floor: String,
    /// 专业（维度含专业时为专业名，否则为空）
    pub specialty: Option<Specialty>,
    /// 清单项目编码（维度含清单项时）
    pub item_code: String,
    /// 清单项名称（维度含清单项时）
    pub item_name: String,
    /// 项目特征（维度含清单项时；行未填特征时回退备注）
    pub item_feature: String,
    pub unit: String,
    /// 合计工程量（已按工程 total_decimals 舍入的各行小计之和）
    pub quantity: f64,
    /// 参与聚合的明细行数
    pub row_count: usize,
    /// 求值失败未计入的行数（同键内）
    pub error_row_count: usize,
    /// 参与聚合的行下标（doc.rows 0-based），可反向定位
    pub row_indices: Vec<usize>,
}

impl SummaryEntry {
    /// 展示用键名，如「一层」/「土建」/「010401001 砌体墙」。
    pub fn key_label(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.floor.is_empty() {
            parts.push(self.floor.clone());
        }
        if let Some(s) = self.specialty {
            parts.push(s.label().to_string());
        }
        if !self.item_name.is_empty() {
            if self.item_code.is_empty() {
                parts.push(self.item_name.clone());
            } else {
                parts.push(format!("{} {}", self.item_code, self.item_name));
            }
        }
        if parts.is_empty() { self.unit.clone() } else { parts.join(" / ") }
    }
}

/// 一行所属楼层：行字段优先，其次来源量测所属图纸楼层，最后「未分楼层」。
pub fn row_floor(doc: &ProjectDoc, row_index: usize) -> String {
    let Some(row) = doc.rows.get(row_index) else {
        return UNASSIGNED_FLOOR.to_string();
    };
    if !row.floor.trim().is_empty() {
        return row.floor.trim().to_string();
    }
    if let Some(mid) = &row.source_measurement_id {
        if let Some(meas) = doc.measurements.iter().find(|m| &m.id == mid) {
            if let Some(drawing) = doc.drawings.iter().find(|d| d.id == meas.drawing_id) {
                if !drawing.floor.trim().is_empty() {
                    return drawing.floor.trim().to_string();
                }
            }
        }
    }
    UNASSIGNED_FLOOR.to_string()
}

/// 按指定维度聚合。结果按（楼层，专业，编码，名称，特征，单位）排序，
/// 「未分楼层」排在具体楼层之后。
pub fn summarize(doc: &ProjectDoc, dimension: SummaryDimension) -> Vec<SummaryEntry> {
    let evals = evaluate_tree(doc);
    // 键: (楼层排序键, 楼层, 专业序, 专业名, 编码, 名称, 特征, 单位)
    type Key = (u8, String, u8, String, String, String, String, String);
    let mut map: BTreeMap<Key, SummaryEntry> = BTreeMap::new();

    for (idx, (row, ev)) in doc.rows.iter().zip(evals.iter()).enumerate() {
        if row.kind != RowKind::Item {
            continue;
        }
        let want_floor = matches!(
            dimension,
            SummaryDimension::Floor | SummaryDimension::FloorSpecialty | SummaryDimension::FloorListItem
        );
        let want_specialty = matches!(
            dimension,
            SummaryDimension::Specialty | SummaryDimension::FloorSpecialty
        );
        let want_item = matches!(
            dimension,
            SummaryDimension::ListItem | SummaryDimension::FloorListItem
        );

        let floor = if want_floor { row_floor(doc, idx) } else { String::new() };
        let specialty = if want_specialty { Some(row.specialty) } else { None };
        let (code, name, feature) = if want_item {
            let feature = if !row.item_feature.trim().is_empty() {
                row.item_feature.trim().to_string()
            } else {
                row.note.trim().to_string()
            };
            (row.item_code.trim().to_string(), row.name.trim().to_string(), feature)
        } else {
            (String::new(), String::new(), String::new())
        };
        let unit = if row.unit.trim().is_empty() { "无单位".to_string() } else { row.unit.trim().to_string() };

        let floor_rank = if floor == UNASSIGNED_FLOOR { 1 } else { 0 };
        let spec_rank = match specialty {
            Some(Specialty::Civil) => 0,
            Some(Specialty::Mep) => 1,
            Some(Specialty::Decoration) => 2,
            Some(Specialty::Rebar) => 3,
            None => 0,
        };
        let key: Key = (
            floor_rank,
            floor.clone(),
            spec_rank,
            specialty.map(|s| s.label().to_string()).unwrap_or_default(),
            code.clone(),
            name.clone(),
            feature.clone(),
            unit.clone(),
        );
        let entry = map.entry(key).or_insert_with(|| SummaryEntry {
            floor,
            specialty,
            item_code: code,
            item_name: name,
            item_feature: feature,
            unit,
            quantity: 0.0,
            row_count: 0,
            error_row_count: 0,
            row_indices: Vec::new(),
        });
        match ev.subtotal {
            Ok(v) => {
                entry.quantity += v;
                entry.row_count += 1;
                entry.row_indices.push(idx);
            }
            Err(_) => entry.error_row_count += 1,
        }
    }
    map.into_values().collect()
}

pub fn summarize_by_floor(doc: &ProjectDoc) -> Vec<SummaryEntry> {
    summarize(doc, SummaryDimension::Floor)
}

pub fn summarize_by_specialty(doc: &ProjectDoc) -> Vec<SummaryEntry> {
    summarize(doc, SummaryDimension::Specialty)
}

pub fn summarize_by_list_item(doc: &ProjectDoc) -> Vec<SummaryEntry> {
    summarize(doc, SummaryDimension::ListItem)
}

/// 三个常用维度一次算齐（汇总页/导出用）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProjectSummary {
    pub by_floor: Vec<SummaryEntry>,
    pub by_specialty: Vec<SummaryEntry>,
    pub by_list_item: Vec<SummaryEntry>,
    /// 明细行总数
    pub item_row_count: usize,
    /// 求值失败的明细行数（未计入任何合计）
    pub error_row_count: usize,
}

pub fn summarize_all(doc: &ProjectDoc) -> ProjectSummary {
    let evals = evaluate_tree(doc);
    let (mut item_row_count, mut error_row_count) = (0usize, 0usize);
    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        if row.kind == RowKind::Item {
            item_row_count += 1;
            if ev.subtotal.is_err() {
                error_row_count += 1;
            }
        }
    }
    ProjectSummary {
        by_floor: summarize_by_floor(doc),
        by_specialty: summarize_by_specialty(doc),
        by_list_item: summarize_by_list_item(doc),
        item_row_count,
        error_row_count,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CalcRow, MeasureKind, MeasurementRecord, SavedCadDrawing};

    fn sample_doc() -> ProjectDoc {
        let meas = MeasurementRecord {
            id: "D01_M001".into(), drawing_id: "D01".into(), layer: "WALL".into(),
            kind: MeasureKind::Length, raw_value: 42.0, unit: "m".into(), label: "墙长".into(),
        };
        let mut wall1 = CalcRow::item(2, Specialty::Civil, "", "砌体墙", "10*0.24", "1", "m³", "240砖墙");
        wall1.floor = "一层".into();
        wall1.item_code = "010401001001".into();
        wall1.item_feature = "240厚页岩砖".into();
        // 二层同清单项：行 floor 空，靠来源量测->图纸楼层（二层）归属
        let mut wall2 = CalcRow::item_from_measurement(2, Specialty::Civil, "砌体墙", "D01_M001*0.1", "m³", "240砖墙", &meas);
        wall2.item_code = "010401001001".into();
        wall2.item_feature = "240厚页岩砖".into();
        let mut floor_row = CalcRow::item(2, Specialty::Decoration, "", "客厅地面", "22.68", "1", "m²", "");
        floor_row.floor = "一层".into();
        let bad = CalcRow::item(2, Specialty::Civil, "", "坏行", "不存在变量*2", "1", "m³", "");
        ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "土建"),
                wall1, wall2, floor_row, bad,
            ],
            drawings: vec![SavedCadDrawing {
                id: "D01".into(), name: "二层平面".into(), floor: "二层".into(),
                ..Default::default()
            }],
            measurements: vec![meas],
            ..Default::default()
        }
    }

    #[test]
    fn summarize_by_floor_specialty_list_item() {
        let doc = sample_doc();
        // 按楼层： 一层 m³ 2.4 / 一层 m² 22.68 / 二层 m³ 4.2 / 未分楼层 m³(坏行 error)
        let by_floor = summarize_by_floor(&doc);
        let find = |floor: &str, unit: &str| by_floor.iter().find(|e| e.floor == floor && e.unit == unit).unwrap();
        assert!((find("一层", "m³").quantity - 2.4).abs() < 1e-9);
        assert!((find("一层", "m²").quantity - 22.68).abs() < 1e-9);
        assert!((find("二层", "m³").quantity - 4.2).abs() < 1e-9, "图纸楼层回退");
        assert_eq!(find(UNASSIGNED_FLOOR, "m³").error_row_count, 1);
        assert_eq!(by_floor.last().unwrap().floor, UNASSIGNED_FLOOR, "未分楼层排最后");

        // 按专业：土建 m³ = 2.4+4.2，装修 m²
        let by_spec = summarize_by_specialty(&doc);
        let civil = by_spec.iter().find(|e| e.specialty == Some(Specialty::Civil)).unwrap();
        assert!((civil.quantity - 6.6).abs() < 1e-9);
        assert_eq!(civil.row_count, 2);
        assert_eq!(civil.error_row_count, 1);

        // 按清单项：同编码/名称/特征/单位跨楼层合并
        let by_item = summarize_by_list_item(&doc);
        let wall = by_item.iter().find(|e| e.item_code == "010401001001").unwrap();
        assert_eq!(wall.item_name, "砌体墙");
        assert_eq!(wall.item_feature, "240厚页岩砖");
        assert!((wall.quantity - 6.6).abs() < 1e-9);
        assert_eq!(wall.row_indices, vec![1, 2]);
        assert_eq!(wall.key_label(), "010401001001 砌体墙");

        let all = summarize_all(&doc);
        assert_eq!(all.item_row_count, 4);
        assert_eq!(all.error_row_count, 1);
        // 楼层+专业复合维度
        let fs = summarize(&doc, SummaryDimension::FloorSpecialty);
        assert!(fs.iter().any(|e| e.floor == "二层" && e.specialty == Some(Specialty::Civil)));
    }
}
