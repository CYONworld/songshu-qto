//! 图纸重导差异：对比旧/新量测集，列出变化及受影响的计算行。
//! 人工覆盖/锁定的受影响行会被标记 `requires_manual_confirm`，
//! `apply_measurement_diff` 不会静默覆盖这类量测（保留旧值待人工确认）。

use crate::formula::{collect_vars, parse_formula};
use crate::{MeasurementRecord, ProjectDoc, ReviewStatus, RowKind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// 工程内持久化的重导差异记录上限（超出丢弃最旧，防止 .gcsp 无限膨胀）。
pub const MAX_DIFF_RECORDS: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum DiffKind {
    Added,
    Removed,
    /// 旧记录缺 kind 字段时的默认值
    #[default]
    Changed,
}

impl DiffKind {
    pub fn label(&self) -> &'static str {
        match self {
            DiffKind::Added => "新增",
            DiffKind::Removed => "删除",
            DiffKind::Changed => "变化",
        }
    }
}

/// 受某条量测变化影响的计算行（随 [`DiffRecord`] 持久化，字段均 serde default）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AffectedRow {
    /// doc.rows 中的 0-based 下标
    #[serde(default)]
    pub row_index: usize,
    #[serde(default)]
    pub var_name: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub manual_override: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub review_status: ReviewStatus,
    /// 手动覆盖或已锁定：重导时不得静默覆盖，须人工确认
    #[serde(default)]
    pub requires_manual_confirm: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MeasurementDiff {
    pub measurement_id: String,
    pub drawing_id: String,
    pub label: String,
    pub kind: DiffKind,
    pub old_value: Option<f64>,
    pub new_value: Option<f64>,
    /// new - old（新增/删除时为 None）
    pub delta: Option<f64>,
    /// 变化百分比（old 为 0 或新增/删除时为 None）
    pub delta_percent: Option<f64>,
    pub old_unit: Option<String>,
    pub new_unit: Option<String>,
    pub unit_changed: bool,
    pub affected_rows: Vec<AffectedRow>,
}

impl MeasurementDiff {
    pub fn has_manual_override(&self) -> bool {
        self.affected_rows.iter().any(|r| r.requires_manual_confirm)
    }
    /// 是否可自动应用（无人工覆盖/锁定行受影响）。
    pub fn can_auto_apply(&self) -> bool { !self.has_manual_override() }

    /// 转为可持久化差异记录。`applied` 表示新值是否已生效
    /// （false = 因人工覆盖/锁定被保留旧值，待人工确认）。
    pub fn to_record(&self, recorded_at: &str, applied: bool) -> DiffRecord {
        DiffRecord::from_diff(self, recorded_at, applied)
    }
}

/// 一条重导差异的持久化记录（存入 `ProjectDoc.diff_records`，随 .gcsp 保存，
/// 供审计表/差异记录导出追溯「何时、哪张图、什么量变了、是否已生效」）。
/// 全部字段 serde default，旧工程无此结构时默认空表。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct DiffRecord {
    /// 记录时间标签（由调用方传入，如 "2026-12-25 10:30"；core 不取系统时钟）
    #[serde(default)]
    pub recorded_at: String,
    #[serde(default)]
    pub measurement_id: String,
    #[serde(default)]
    pub drawing_id: String,
    /// 来源标签（量测 label）
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub kind: DiffKind,
    #[serde(default)]
    pub old_value: Option<f64>,
    #[serde(default)]
    pub new_value: Option<f64>,
    #[serde(default)]
    pub delta: Option<f64>,
    #[serde(default)]
    pub delta_percent: Option<f64>,
    #[serde(default)]
    pub old_unit: Option<String>,
    #[serde(default)]
    pub new_unit: Option<String>,
    #[serde(default)]
    pub unit_changed: bool,
    #[serde(default)]
    pub affected_rows: Vec<AffectedRow>,
    /// 新值是否已生效；false = 待人工确认（人工覆盖/锁定行受影响，保留旧值）
    #[serde(default)]
    pub applied: bool,
    /// 备注（人工确认结论等，可编辑）
    #[serde(default)]
    pub note: String,
}

impl DiffRecord {
    pub fn from_diff(diff: &MeasurementDiff, recorded_at: &str, applied: bool) -> Self {
        Self {
            recorded_at: recorded_at.to_string(),
            measurement_id: diff.measurement_id.clone(),
            drawing_id: diff.drawing_id.clone(),
            label: diff.label.clone(),
            kind: diff.kind,
            old_value: diff.old_value,
            new_value: diff.new_value,
            delta: diff.delta,
            delta_percent: diff.delta_percent,
            old_unit: diff.old_unit.clone(),
            new_unit: diff.new_unit.clone(),
            unit_changed: diff.unit_changed,
            affected_rows: diff.affected_rows.clone(),
            applied,
            note: String::new(),
        }
    }

    /// 处理状态标签：已自动应用 / 待人工确认。
    pub fn status_label(&self) -> &'static str {
        if self.applied { "已自动应用" } else { "待人工确认" }
    }
}

fn affected_rows_for(doc: &ProjectDoc, measurement_id: &str) -> Vec<AffectedRow> {
    let mut out = Vec::new();
    for (idx, row) in doc.rows.iter().enumerate() {
        if row.kind != RowKind::Item {
            continue;
        }
        let by_source = row.source_measurement_id.as_deref() == Some(measurement_id);
        let by_formula = [&row.formula, &row.count_expr].iter().any(|text| {
            match parse_formula(text) {
                Ok(Some(ast)) => {
                    let mut refs = Vec::new();
                    collect_vars(&ast, &mut refs);
                    refs.iter().any(|r| r == measurement_id)
                }
                _ => false,
            }
        });
        if by_source || by_formula {
            out.push(AffectedRow {
                row_index: idx,
                var_name: row.var_name.trim().to_string(),
                name: row.name.clone(),
                manual_override: row.manual_override,
                locked: row.locked,
                review_status: row.review_status,
                requires_manual_confirm: row.requires_manual_confirm(),
            });
        }
    }
    out
}

/// 对比旧/新量测集（按 id 匹配），只返回新增/删除/变化项，
/// 每项带旧值/新值/差额/受影响行。数值容差 1e-9；单位或 kind 变化也算变化。
pub fn diff_measurements(
    doc: &ProjectDoc,
    old: &[MeasurementRecord],
    new: &[MeasurementRecord],
) -> Vec<MeasurementDiff> {
    let old_map: HashMap<&str, &MeasurementRecord> = old.iter().map(|m| (m.id.as_str(), m)).collect();
    let new_map: HashMap<&str, &MeasurementRecord> = new.iter().map(|m| (m.id.as_str(), m)).collect();
    let mut diffs = Vec::new();

    for n in new {
        match old_map.get(n.id.as_str()) {
            None => diffs.push(MeasurementDiff {
                measurement_id: n.id.clone(),
                drawing_id: n.drawing_id.clone(),
                label: n.label.clone(),
                kind: DiffKind::Added,
                old_value: None,
                new_value: Some(n.raw_value),
                delta: None,
                delta_percent: None,
                old_unit: None,
                new_unit: Some(n.unit.clone()),
                unit_changed: false,
                affected_rows: affected_rows_for(doc, &n.id),
            }),
            Some(o) => {
                let delta = n.raw_value - o.raw_value;
                let unit_changed = o.unit.trim() != n.unit.trim();
                if delta.abs() > 1e-9 || unit_changed || o.kind != n.kind {
                    diffs.push(MeasurementDiff {
                        measurement_id: n.id.clone(),
                        drawing_id: n.drawing_id.clone(),
                        label: n.label.clone(),
                        kind: DiffKind::Changed,
                        old_value: Some(o.raw_value),
                        new_value: Some(n.raw_value),
                        delta: Some(delta),
                        delta_percent: if o.raw_value.abs() > 1e-12 {
                            Some(delta / o.raw_value * 100.0)
                        } else {
                            None
                        },
                        old_unit: Some(o.unit.clone()),
                        new_unit: Some(n.unit.clone()),
                        unit_changed,
                        affected_rows: affected_rows_for(doc, &n.id),
                    });
                }
            }
        }
    }
    for o in old {
        if !new_map.contains_key(o.id.as_str()) {
            diffs.push(MeasurementDiff {
                measurement_id: o.id.clone(),
                drawing_id: o.drawing_id.clone(),
                label: o.label.clone(),
                kind: DiffKind::Removed,
                old_value: Some(o.raw_value),
                new_value: None,
                delta: None,
                delta_percent: None,
                old_unit: Some(o.unit.clone()),
                new_unit: None,
                unit_changed: false,
                affected_rows: affected_rows_for(doc, &o.id),
            });
        }
    }
    diffs
}

/// 把新量测集应用到 doc：无人工覆盖/锁定行受影响的变化自动生效；
/// 受人工覆盖/锁定行影响的变化/删除保留旧量测（不静默覆盖），
/// 待人工确认后再处理。返回完整差异列表供 UI 展示。
/// 同时把每条差异追加进 `doc.diff_records` 持久化审计（上限
/// [`MAX_DIFF_RECORDS`] 条，超出丢弃最旧）；记录时间为空，
/// 需带时间戳时用 [`apply_measurement_diff_at`]。
pub fn apply_measurement_diff(doc: &mut ProjectDoc, new: &[MeasurementRecord]) -> Vec<MeasurementDiff> {
    apply_measurement_diff_at(doc, new, "")
}

/// 同 [`apply_measurement_diff`]，并为差异记录写入调用方提供的时间标签
/// （如 "2026-12-25 10:30"，core 不取系统时钟以保持可测/跨平台一致）。
pub fn apply_measurement_diff_at(
    doc: &mut ProjectDoc,
    new: &[MeasurementRecord],
    recorded_at: &str,
) -> Vec<MeasurementDiff> {
    let diffs = diff_measurements(doc, &doc.measurements.clone(), new);
    let hold_ids: HashSet<&str> = diffs
        .iter()
        .filter(|d| !d.can_auto_apply())
        .map(|d| d.measurement_id.as_str())
        .collect();
    let old_map: HashMap<String, MeasurementRecord> =
        doc.measurements.iter().map(|m| (m.id.clone(), m.clone())).collect();

    let mut merged: Vec<MeasurementRecord> = Vec::new();
    for n in new {
        if hold_ids.contains(n.id.as_str()) {
            if let Some(o) = old_map.get(&n.id) {
                merged.push(o.clone()); // 保留旧值，待人工确认
                continue;
            }
        }
        merged.push(n.clone());
    }
    // 被删除但需人工确认的旧量测也保留
    for d in &diffs {
        if d.kind == DiffKind::Removed && hold_ids.contains(d.measurement_id.as_str()) {
            if let Some(o) = old_map.get(&d.measurement_id) {
                merged.push(o.clone());
            }
        }
    }
    doc.measurements = merged;
    // 持久化差异记录：自动生效与待人工确认都留痕，供审计导出
    for d in &diffs {
        doc.diff_records.push(d.to_record(recorded_at, d.can_auto_apply()));
    }
    if doc.diff_records.len() > MAX_DIFF_RECORDS {
        let excess = doc.diff_records.len() - MAX_DIFF_RECORDS;
        doc.diff_records.drain(..excess);
    }
    diffs
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CalcRow, MeasureKind, Specialty};

    fn meas(id: &str, v: f64) -> MeasurementRecord {
        MeasurementRecord {
            id: id.into(),
            drawing_id: "D01".into(),
            layer: "ROOM".into(),
            kind: MeasureKind::Area,
            raw_value: v,
            unit: "m²".into(),
            label: format!("{id} 面积"),
        }
    }

    fn doc() -> ProjectDoc {
        let m1 = meas("D01_M001", 20.0);
        let m2 = meas("D01_M002", 10.0);
        let mut manual = CalcRow::item_from_measurement(1, Specialty::Decoration, "手改行", "D01_M002*1.05[损耗]", "m²", "", &m2);
        manual.manual_override = true;
        manual.review_status = ReviewStatus::ManualOverride;
        ProjectDoc {
            schema_version: 2,
            project_name: "测试".into(),
            expr_decimals: 4,
            total_decimals: 3,
            rows: vec![
                CalcRow::item_from_measurement(1, Specialty::Decoration, "自动行", "D01_M001", "m²", "", &m1),
                manual,
            ],
            drawings: Vec::new(),
            measurements: vec![m1, m2],
            mappings: Vec::new(),
            custom_templates: Vec::new(),
            parameters: Vec::new(),
            diff_records: Vec::new(),
        }
    }

    #[test]
    fn diff_changed_added_removed_and_manual_flag() {
        let doc = doc();
        let new = vec![meas("D01_M001", 22.0), meas("D01_M002", 11.0), meas("D01_M003", 5.0)];
        let diffs = diff_measurements(&doc, &doc.measurements, &new);
        assert_eq!(diffs.len(), 3);
        let d1 = &diffs[0];
        assert_eq!(d1.kind, DiffKind::Changed);
        assert_eq!(d1.old_value, Some(20.0));
        assert_eq!(d1.new_value, Some(22.0));
        assert_eq!(d1.delta, Some(2.0));
        assert_eq!(d1.delta_percent, Some(10.0));
        assert_eq!(d1.affected_rows.len(), 1);
        assert!(d1.can_auto_apply());
        let d2 = &diffs[1];
        assert!(d2.has_manual_override());
        assert!(!d2.can_auto_apply());
        assert_eq!(diffs[2].kind, DiffKind::Added);

        let removed = diff_measurements(&doc, &doc.measurements, &[]);
        assert_eq!(removed.len(), 2);
        assert!(removed.iter().all(|d| d.kind == DiffKind::Removed));
    }

    #[test]
    fn apply_keeps_manual_override_measurement() {
        let mut doc = doc();
        let new = vec![meas("D01_M001", 22.0), meas("D01_M002", 11.0)];
        let diffs = apply_measurement_diff(&mut doc, &new);
        assert_eq!(diffs.len(), 2);
        let vals: HashMap<&str, f64> = doc.measurements.iter().map(|m| (m.id.as_str(), m.raw_value)).collect();
        assert_eq!(vals["D01_M001"], 22.0, "自动行量测应更新");
        assert_eq!(vals["D01_M002"], 10.0, "人工覆盖行量测不得静默覆盖");
    }

    #[test]
    fn unchanged_is_empty() {
        let doc = doc();
        assert!(diff_measurements(&doc, &doc.measurements, &doc.measurements.clone()).is_empty());
    }

    #[test]
    fn apply_appends_persisted_diff_records() {
        let mut doc = doc();
        let new = vec![meas("D01_M001", 22.0), meas("D01_M002", 11.0), meas("D01_M003", 5.0)];
        let diffs = apply_measurement_diff_at(&mut doc, &new, "2026-12-25 10:30");
        assert_eq!(diffs.len(), 3);
        assert_eq!(doc.diff_records.len(), 3, "每条差异都应留痕");
        let rec = |id: &str| doc.diff_records.iter().find(|r| r.measurement_id == id).unwrap();
        let r1 = rec("D01_M001");
        assert_eq!(r1.recorded_at, "2026-12-25 10:30");
        assert_eq!(r1.kind, DiffKind::Changed);
        assert_eq!(r1.old_value, Some(20.0));
        assert_eq!(r1.new_value, Some(22.0));
        assert_eq!(r1.delta_percent, Some(10.0));
        assert!(r1.applied, "自动行差异已生效");
        assert_eq!(r1.status_label(), "已自动应用");
        assert_eq!(r1.affected_rows.len(), 1);
        let r2 = rec("D01_M002");
        assert!(!r2.applied, "人工覆盖行差异待确认、未生效");
        assert_eq!(r2.status_label(), "待人工确认");
        assert!(r2.affected_rows[0].manual_override);
        assert_eq!(rec("D01_M003").kind, DiffKind::Added);

        // 随工程 JSON 往返持久化
        let txt = serde_json::to_string(&doc).unwrap();
        let back = ProjectDoc::from_json_str(&txt).unwrap();
        assert_eq!(back.diff_records, doc.diff_records);
        // 旧工程 JSON 无 diff_records 字段默认空表
        let old = r#"{"schema_version":2,"project_name":"旧","expr_decimals":4,
            "total_decimals":3,"rows":[]}"#;
        assert!(ProjectDoc::from_json_str(old).unwrap().diff_records.is_empty());
    }

    #[test]
    fn diff_records_capped_at_max() {
        let mut doc = doc();
        doc.diff_records = (0..MAX_DIFF_RECORDS)
            .map(|i| DiffRecord { measurement_id: format!("OLD{i}"), ..Default::default() })
            .collect();
        let new = vec![meas("D01_M001", 21.0), meas("D01_M002", 10.0)];
        apply_measurement_diff(&mut doc, &new);
        assert_eq!(doc.diff_records.len(), MAX_DIFF_RECORDS);
        assert_eq!(doc.diff_records[0].measurement_id, "OLD1", "最旧一条被丢弃");
        assert_eq!(doc.diff_records.last().unwrap().measurement_id, "D01_M001");
        assert_eq!(doc.diff_records.last().unwrap().recorded_at, "");
    }
}
