mod pdf;
pub use pdf::{export_to_pdf, export_to_pdf_scoped};

use gcsp_core::formula::{parse_formula, to_excel_formula};
use gcsp_core::{
    CalcRow, DEFAULT_SHEET_ID, DiffRecord, DiffReportSummary, EvalRowOutput, MeasurementDiff,
    ProjectDoc, ReviewStatus, RowKind, SummaryDimension, builtin_constants, counts_toward_total,
    diff_report_summary, evaluate_tree, is_summary_detail_row, parameter_vars,
    summarize_by_list_item, summarize_sheet, unassigned_material_totals_with_evals,
    unassigned_material_warning,
};

/// 计算书 sheet 名（beta.8 前单页名；现计算书按计算表分 sheet 页、
/// 页名取计算表名，本常量保留兼容旧引用）。
pub const DETAIL_SHEET_NAME: &str = "树状工程量计算书";
/// 清单格式 sheet 名：序号/项目编码/项目名称/项目特征/单位/工程量。
pub const BILL_SHEET_NAME: &str = "工程量清单";
/// 分类汇总 sheet 名。
pub const SUMMARY_SHEET_NAME: &str = "工程量分类汇总表";
/// 工程参数表 sheet 名（层高/墙厚/保温系数…，公式引用来源可审计）。
pub const PARAMETER_SHEET_NAME: &str = "工程参数表";
/// 审计表 sheet 名：逐明细行来源/核对状态/人工覆盖/锁定/公式/工程量。
pub const AUDIT_SHEET_NAME: &str = "审计表";
/// 差异记录 sheet 名：图纸重导差异（旧值/新值/差额/处理状态/受影响行）。
pub const DIFF_SHEET_NAME: &str = "差异记录";
/// 独立差异报告工作簿的概要 sheet 名（计数/按图纸分组/变化幅度 Top）。
pub const DIFF_REPORT_SUMMARY_SHEET_NAME: &str = "差异概要";
/// 独立差异报告工作簿的明细 sheet 名（逐条旧值/新值/差额/待确认/受影响行）。
pub const DIFF_REPORT_DETAIL_SHEET_NAME: &str = "差异明细";

// ---- beta.8 多计算表导出范围口径 ----
// `sheet_id: None` = 全部工程总表（所有计算表）；`Some(id)` = 当前
// 计算表（`Some("")` = 当前表；行归属取 core effective 口径：
// 空 = 当前表、未知 id = 第一张表）。求值始终在全工程上做，
// 清单/分类汇总/审计/明细只按范围过滤行；不计入总量行仍按
// [`counts_toward_total`] 排除出总量。

/// 导出范围口径文案（标题行明示）：全部总表 / 当前计算表名。
pub fn export_scope_label(doc: &ProjectDoc, sheet_id: Option<&str>) -> String {
    match sheet_id {
        None => "全部工程总表（所有计算表）".to_string(),
        Some(id) => format!("当前计算表：{}", sheet_display_name(doc, id)),
    }
}

/// 范围 id 解析：空串 = 当前表（与 core `summarize_sheet` 一致），
/// 未知 id 原样保留（范围内无行，不静默改指第一张表）。
pub(crate) fn resolve_scope_id(doc: &ProjectDoc, id: &str) -> String {
    let id = id.trim();
    if id.is_empty() {
        doc.effective_active_sheet_id()
    } else {
        id.to_string()
    }
}

/// 一行所属计算表 id：core effective 口径（空 = 当前表，
/// 未知 id = 第一张表，见 gcsp-core sheets 模块单一事实源）。
pub(crate) fn row_sheet_id(doc: &ProjectDoc, row: &CalcRow) -> String {
    doc.effective_sheet_id(row)
}

/// 一行是否在导出范围内（`None` = 全部）。
pub(crate) fn row_in_scope(doc: &ProjectDoc, row: &CalcRow, sheet_id: Option<&str>) -> bool {
    match sheet_id {
        None => true,
        Some(id) => row_sheet_id(doc, row) == resolve_scope_id(doc, id),
    }
}

/// 计算表展示名：表名非空用表名；默认表无名回退「计算表1」
/// （core 建表默认名），其余未知 id 回退 id 本身（不编造名称）。
pub(crate) fn sheet_display_name(doc: &ProjectDoc, id: &str) -> String {
    let id = resolve_scope_id(doc, id);
    let name = doc.sheet_name(&id).trim();
    if !name.is_empty() {
        name.to_string()
    } else if id == DEFAULT_SHEET_ID {
        "计算表1".to_string()
    } else {
        id
    }
}

/// 本次导出要出的计算表页（id, 展示名）：当前范围只出一张；
/// 全部范围按 `doc.sheets` 顺序（行 effective 归属到的表若不在
/// 清单中追加在后），无表时合成默认表一张（旧工程兼容）。
pub(crate) fn calc_sheets_for_export(
    doc: &ProjectDoc,
    sheet_id: Option<&str>,
) -> Vec<(String, String)> {
    if let Some(id) = sheet_id {
        let id = resolve_scope_id(doc, id);
        return vec![(id.clone(), sheet_display_name(doc, &id))];
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for sheet in &doc.sheets {
        let id = sheet.id.trim().to_string();
        if !out.iter().any(|(existing, _)| existing == &id) {
            out.push((id.clone(), sheet_display_name(doc, &id)));
        }
    }
    for row in &doc.rows {
        let id = row_sheet_id(doc, row);
        if !out.iter().any(|(existing, _)| existing == &id) {
            out.push((id.clone(), sheet_display_name(doc, &id)));
        }
    }
    if out.is_empty() {
        out.push((
            DEFAULT_SHEET_ID.to_string(),
            sheet_display_name(doc, DEFAULT_SHEET_ID),
        ));
    }
    out
}

/// 计算表名 → Excel sheet 页名：非法字符 `[]:*?/\\` 与控制字符换
/// `_`，去首尾空白/单引号，截断 31 字符，与已用页名（含固定页名，
/// 大小写不敏感）重名时追加 ` (2)`/` (3)`… 并相应缩短原名。
fn excel_sheet_name(raw: &str, used_lower: &mut std::collections::HashSet<String>) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if matches!(c, '[' | ']' | ':' | '*' | '?' | '/' | '\\') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('\'').trim();
    let base: String = if cleaned.is_empty() {
        "计算表".to_string()
    } else {
        cleaned.chars().take(31).collect()
    };
    let mut candidate = base.clone();
    let mut n = 2usize;
    while used_lower.contains(&candidate.to_lowercase()) {
        let suffix = format!(" ({n})");
        let keep = 31usize.saturating_sub(suffix.chars().count());
        candidate = format!("{}{suffix}", base.chars().take(keep).collect::<String>());
        n += 1;
    }
    used_lower.insert(candidate.to_lowercase());
    candidate
}

/// 清单 sheet 的一行（按清单项聚合后）。
#[derive(Debug, Clone, PartialEq)]
pub struct BillOfQuantitiesRow {
    pub seq: usize,
    pub item_code: String,
    pub item_name: String,
    pub item_feature: String,
    pub unit: String,
    pub quantity: f64,
    pub row_count: usize,
    pub error_row_count: usize,
}

/// 清单行数据：按清单项（编码+名称+特征+单位）聚合明细行工程量。
/// 编码未填时为空串（不编造清单编码，由用户在计算行补填后重导出）。
/// 房间逐间子行不入清单（同组地面/踢脚线/墙面汇总行是结算行，
/// 防双计，beta.31 C1）；逐间明细在计算书/审计表附表中列示。
pub fn bill_of_quantities_rows(doc: &ProjectDoc) -> Vec<BillOfQuantitiesRow> {
    bill_of_quantities_rows_scoped(doc, None)
}

/// 同 [`bill_of_quantities_rows`]，按导出范围过滤行（beta.8）：
/// `None` = 全部工程总表（走 core 聚合，口径不变）；`Some(id)` =
/// 当前计算表，只聚合该表行（core `summarize_sheet`，各表之和 =
/// 全部总表；不计入总量/汇总子行仍排除）。
pub fn bill_of_quantities_rows_scoped(
    doc: &ProjectDoc,
    sheet_id: Option<&str>,
) -> Vec<BillOfQuantitiesRow> {
    let entries = match sheet_id {
        None => summarize_by_list_item(doc),
        Some(id) => summarize_sheet(doc, id, SummaryDimension::ListItem),
    };
    entries
        .into_iter()
        .enumerate()
        .map(|(i, e)| BillOfQuantitiesRow {
            seq: i + 1,
            item_code: e.item_code,
            item_name: e.item_name,
            item_feature: e.item_feature,
            unit: e.unit,
            quantity: e.quantity,
            row_count: e.row_count,
            error_row_count: e.error_row_count,
        })
        .collect()
}

/// 分类汇总（专业+名称+单位，范围过滤版）：只计范围内
/// [`counts_toward_total`] 的结算行求值成功量。
fn summary_items_scoped(
    doc: &ProjectDoc,
    evals: &[EvalRowOutput],
    sheet_id: Option<&str>,
) -> std::collections::BTreeMap<(String, String, String), f64> {
    let mut items: std::collections::BTreeMap<(String, String, String), f64> =
        std::collections::BTreeMap::new();
    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        if !row_in_scope(doc, row, sheet_id) || !counts_toward_total(row) {
            continue;
        }
        if let Ok(v) = ev.subtotal {
            *items
                .entry((
                    row.specialty.label().to_string(),
                    row.name.clone(),
                    row.unit.clone(),
                ))
                .or_insert(0.0) += v;
        }
    }
    items
}
/// 审计表一行（每个明细计算行一行，分组行不入审计表）。
#[derive(Debug, Clone, PartialEq)]
pub struct AuditRow {
    pub seq: usize,
    /// 树状编号，如 "1.2.3"，与计算书 sheet 对应定位
    pub tree_code: String,
    pub name: String,
    /// 部位（beta.7，行 location 原样）
    pub location: String,
    /// 不计入总量标志（beta.7）：true 时 quantity 仍列示但未进
    /// 分组小计/分类汇总/清单总量
    pub exclude_from_total: bool,
    pub specialty: String,
    /// 来源标签：行 source_label → 来源量测 label → 空（无图纸来源）
    pub source_label: String,
    /// 来源量测 ID，如 "D01_M001"；无来源为空串
    pub source_measurement_id: String,
    /// 有效核对状态（求值出错=错误，人工覆盖其次）
    pub review_status: ReviewStatus,
    pub manual_override: bool,
    pub override_reason: String,
    pub locked: bool,
    pub formula: String,
    pub count_expr: String,
    pub unit: String,
    /// 工程量（求值失败为 None，见 error）
    pub quantity: Option<f64>,
    pub error: Option<String>,
    pub note: String,
    /// 逐笔行生成规则版本（段记录 rule_version）；无段行/旧数据为空串
    pub rule_version: String,
    /// 逐笔行生成时参数快照（如「层高=5.5m 梁高=0.6m」）；无段行为空串
    pub param_snapshot: String,
    /// 段记录最近更新时间；无段行/未打戳为空串
    pub updated_at: String,
    /// 段记录人工核对确认时间；无段行/未确认为空串
    pub verified_at: String,
    /// 所属计算表 id（beta.8，core effective 归属：空行归当前表）
    pub sheet_id: String,
    /// 所属计算表展示名（beta.8，审计表「计算表」列）
    pub sheet_name: String,
}

/// 审计表数据：逐明细行列出来源追溯与核对/覆盖/锁定状态，供第三方复核。
/// 含房间逐间子行与汇总行（附表逐间明细，beta.31 C1；子行备注带
/// 汇总子行标记，与清单只计汇总行区分）。
pub fn audit_rows(doc: &ProjectDoc) -> Vec<AuditRow> {
    audit_rows_scoped(doc, None)
}

/// 同 [`audit_rows`]，按导出范围过滤行（beta.8）：`None` = 全部
/// 计算表，`Some(id)` = 当前计算表；序号在范围内重新编号。
pub fn audit_rows_scoped(doc: &ProjectDoc, sheet_id: Option<&str>) -> Vec<AuditRow> {
    let evals = evaluate_tree(doc);
    let mut out = Vec::new();
    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        if row.kind != RowKind::Item || !row_in_scope(doc, row, sheet_id) {
            continue;
        }
        let source_label = row
            .source_label
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                row.source_measurement_id.as_ref().and_then(|mid| {
                    doc.measurements
                        .iter()
                        .find(|m| &m.id == mid)
                        .map(|m| m.label.clone())
                })
            })
            .unwrap_or_default();
        out.push(AuditRow {
            seq: out.len() + 1,
            tree_code: ev.tree_code.clone(),
            name: row.name.clone(),
            location: row.location.clone(),
            exclude_from_total: row.exclude_from_total,
            specialty: row.specialty.label().to_string(),
            source_label,
            source_measurement_id: row.source_measurement_id.clone().unwrap_or_default(),
            review_status: row.effective_review_status(ev.subtotal.is_err()),
            manual_override: row.manual_override,
            override_reason: row.override_reason.clone(),
            locked: row.locked,
            formula: row.formula.clone(),
            count_expr: row.count_expr.clone(),
            unit: row.unit.clone(),
            quantity: ev.subtotal.as_ref().ok().copied(),
            error: ev.subtotal.as_ref().err().cloned(),
            note: row.note.clone(),
            rule_version: row
                .seg
                .as_ref()
                .map(|s| s.rule_version.clone())
                .unwrap_or_default(),
            param_snapshot: row
                .seg
                .as_ref()
                .map(|s| s.param_snapshot.clone())
                .unwrap_or_default(),
            updated_at: row
                .seg
                .as_ref()
                .map(|s| s.updated_at.clone())
                .unwrap_or_default(),
            verified_at: row
                .seg
                .as_ref()
                .map(|s| s.verified_at.clone())
                .unwrap_or_default(),
            sheet_id: row_sheet_id(doc, row),
            sheet_name: sheet_display_name(doc, &row_sheet_id(doc, row)),
        });
    }
    out
}

/// 差异记录「受影响行」列文本：`行{下标+1} {名称}（人工覆盖/锁定）`，多行以「；」连接。
pub fn diff_affected_rows_text(record: &DiffRecord) -> String {
    record
        .affected_rows
        .iter()
        .map(|r| {
            let mut flags = Vec::new();
            if r.manual_override {
                flags.push("人工覆盖");
            }
            if r.locked {
                flags.push("锁定");
            }
            if flags.is_empty() {
                format!("行{} {}", r.row_index + 1, r.name)
            } else {
                format!("行{} {}（{}）", r.row_index + 1, r.name, flags.join("/"))
            }
        })
        .collect::<Vec<_>>()
        .join("；")
}

use rust_xlsxwriter::*;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// 导出 Excel（全部工程总表）：计算书按计算表分 sheet 页（页名取
/// 计算表名），其后清单/分类汇总/工程参数/审计表/差异记录。
/// 差异记录取工程内持久化的 `doc.diff_records`（重导时自动追加）。
pub fn export_to_xlsx(doc: &ProjectDoc, path: &Path) -> Result<(), String> {
    export_impl(doc, &[], path, None)
}

/// 按范围导出 Excel 工作簿（beta.8）：`sheet_id = None` 为全部
/// 工程总表（所有计算表，计算书逐表分 sheet 页，清单/分类汇总/
/// 审计表含所有表行）；`Some(id)` 为当前计算表（只出该表计算书页，
/// 清单/分类汇总/审计表只含该表行）。各表标题行明示口径
/// （见 [`export_scope_label`]），不计入总量行仍排除出总量。
pub fn export_workbook_scoped(
    doc: &ProjectDoc,
    path: &Path,
    sheet_id: Option<&str>,
) -> Result<(), String> {
    export_impl(doc, &[], path, sheet_id)
}

/// [`export_workbook_scoped`] 的别名（与 `export_to_xlsx` 命名对齐）。
pub fn export_to_xlsx_scoped(
    doc: &ProjectDoc,
    path: &Path,
    sheet_id: Option<&str>,
) -> Result<(), String> {
    export_workbook_scoped(doc, path, sheet_id)
}

/// 同 [`export_to_xlsx`]，并把本次重导的瞬时差异（尚未持久化时）
/// 追加到差异记录 sheet（接在工程已存记录之后，处理状态按
/// 是否可自动应用判定）。已用 apply_measurement_diff 写入
/// `doc.diff_records` 的差异不要重复传入。
pub fn export_to_xlsx_with_diffs(
    doc: &ProjectDoc,
    diffs: &[MeasurementDiff],
    path: &Path,
) -> Result<(), String> {
    let extra: Vec<DiffRecord> = diffs
        .iter()
        .map(|d| d.to_record("", d.can_auto_apply()))
        .collect();
    export_impl(doc, &extra, path, None)
}

/// 独立导出图纸版本对比数量差异报告工作簿（概要 + 明细两个 sheet），
/// 不依赖完整工程文档：概要含总数/新增/删除/变化/待确认计数、按图纸
/// 分组与变化幅度 Top；明细逐条列旧值/新值/差额/变化%/处理状态/
/// 待确认标记/受影响行。处理状态按是否可自动应用判定
/// （可自动应用 / 待人工确认）。空差异也生成带占位行的工作簿。
pub fn export_diff_report_xlsx(diffs: &[MeasurementDiff], path: &Path) -> Result<(), String> {
    let summary = diff_report_summary(diffs);
    let rows: Vec<(DiffRecord, &'static str)> = diffs
        .iter()
        .map(|d| {
            let status = if d.can_auto_apply() {
                "可自动应用"
            } else {
                "待人工确认"
            };
            (d.to_record("", d.can_auto_apply()), status)
        })
        .collect();
    export_diff_report_impl(&summary, &rows, path)
}

/// 同 [`export_diff_report_xlsx`]，但输入工程内持久化的差异记录
/// （保留记录时间/已生效状态/备注，概要按记录内容重新汇总）。
pub fn export_diff_records_report_xlsx(records: &[DiffRecord], path: &Path) -> Result<(), String> {
    let diffs: Vec<MeasurementDiff> = records
        .iter()
        .map(|r| MeasurementDiff {
            measurement_id: r.measurement_id.clone(),
            drawing_id: r.drawing_id.clone(),
            label: r.label.clone(),
            kind: r.kind,
            old_value: r.old_value,
            new_value: r.new_value,
            delta: r.delta,
            delta_percent: r.delta_percent,
            old_unit: r.old_unit.clone(),
            new_unit: r.new_unit.clone(),
            unit_changed: r.unit_changed,
            affected_rows: r.affected_rows.clone(),
        })
        .collect();
    // 待确认以记录的 applied 为准（与 affected_rows 推导可能不一致时以留痕为准），
    // 故概要的待确认数按记录重算，其余计数与 diffs 汇总一致。
    let mut summary = diff_report_summary(&diffs);
    summary.pending_confirm_count = records.iter().filter(|r| !r.applied).count();
    for group in &mut summary.by_drawing {
        group.pending_confirm_count = records
            .iter()
            .filter(|r| r.drawing_id == group.drawing_id && !r.applied)
            .count();
    }
    let rows: Vec<(DiffRecord, &'static str)> = records
        .iter()
        .map(|r| (r.clone(), r.status_label()))
        .collect();
    export_diff_report_impl(&summary, &rows, path)
}

fn export_diff_report_impl(
    summary: &DiffReportSummary,
    rows: &[(DiffRecord, &'static str)],
    path: &Path,
) -> Result<(), String> {
    let mut workbook = Workbook::new();
    // 与 export_impl 相同的配色（标题/表头/分组/数量/警告/来源/状态）
    let title_fmt = Format::new()
        .set_bold()
        .set_font_size(14)
        .set_align(FormatAlign::Center);
    let header_fmt = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0xEFF3F8))
        .set_font_color(Color::RGB(0x1E293B))
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Center)
        .set_align(FormatAlign::VerticalCenter);
    let grp_fmt = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0xE8EEF5))
        .set_border(FormatBorder::Thin);
    let left_fmt = Format::new()
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Left);
    let center_fmt = Format::new()
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Center);
    let qty_fmt = Format::new()
        .set_bold()
        .set_font_color(Color::RGB(0x1D4ED8))
        .set_border(FormatBorder::Thin)
        .set_num_format("0.000")
        .set_align(FormatAlign::Right);
    let count_fmt = Format::new()
        .set_border(FormatBorder::Thin)
        .set_num_format("0")
        .set_align(FormatAlign::Right);
    let pct_fmt = Format::new()
        .set_border(FormatBorder::Thin)
        .set_num_format("0.00")
        .set_align(FormatAlign::Right);
    let warn_fmt = Format::new()
        .set_bold()
        .set_font_color(Color::RGB(0xB45309))
        .set_background_color(Color::RGB(0xFEF3C7))
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Center);
    let source_fmt = Format::new()
        .set_font_color(Color::RGB(0x1E40AF))
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Left)
        .set_text_wrap();
    let ok_fmt = Format::new()
        .set_font_color(Color::RGB(0x15803D))
        .set_background_color(Color::RGB(0xDCFCE7))
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Center);

    // ---- 概要 sheet：指标计数 + 按图纸分组 + 变化幅度 Top ----
    let mut ws = Worksheet::new();
    ws.set_name(DIFF_REPORT_SUMMARY_SHEET_NAME)
        .map_err(|e| e.to_string())?;
    ws.merge_range(0, 0, 0, 5, "图纸版本对比数量差异报告", &title_fmt)
        .map_err(|e| e.to_string())?;
    ws.set_row_height(0, 28).map_err(|e| e.to_string())?;
    for (col, w) in [36.0, 16.0, 14.0, 14.0, 14.0, 16.0].iter().enumerate() {
        ws.set_column_width(col as u16, *w)
            .map_err(|e| e.to_string())?;
    }
    let mut r: u32 = 1;
    ws.write_with_format(r, 0, "指标", &header_fmt)
        .map_err(|e| e.to_string())?;
    ws.write_with_format(r, 1, "数量", &header_fmt)
        .map_err(|e| e.to_string())?;
    r += 1;
    for (name, count) in [
        ("差异总数", summary.total),
        ("新增", summary.added),
        ("删除", summary.removed),
        ("变化", summary.changed),
        ("待人工确认", summary.pending_confirm_count),
        ("单位变化", summary.unit_changed_count),
        ("受影响计算行", summary.affected_row_count),
    ] {
        let name_fmt = if name == "待人工确认" && count > 0 {
            &warn_fmt
        } else {
            &left_fmt
        };
        ws.write_with_format(r, 0, name, name_fmt)
            .map_err(|e| e.to_string())?;
        ws.write_with_format(r, 1, count as i64, &count_fmt)
            .map_err(|e| e.to_string())?;
        r += 1;
    }
    r += 1;
    ws.merge_range(r, 0, r, 5, "按图纸分组", &grp_fmt)
        .map_err(|e| e.to_string())?;
    r += 1;
    for (col, h) in ["图纸ID", "总数", "新增", "删除", "变化", "待确认"]
        .iter()
        .enumerate()
    {
        ws.write_with_format(r, col as u16, *h, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    r += 1;
    if summary.by_drawing.is_empty() {
        ws.write_with_format(r, 0, "（无差异）", &left_fmt)
            .map_err(|e| e.to_string())?;
        r += 1;
    }
    for g in &summary.by_drawing {
        let drawing = if g.drawing_id.trim().is_empty() {
            "（未标注图纸）"
        } else {
            g.drawing_id.as_str()
        };
        ws.write_with_format(r, 0, drawing, &left_fmt)
            .map_err(|e| e.to_string())?;
        for (col, count) in [
            g.total,
            g.added,
            g.removed,
            g.changed,
            g.pending_confirm_count,
        ]
        .iter()
        .enumerate()
        {
            let fmt = if col == 4 && *count > 0 {
                &warn_fmt
            } else {
                &count_fmt
            };
            ws.write_with_format(r, (col + 1) as u16, *count as i64, fmt)
                .map_err(|e| e.to_string())?;
        }
        r += 1;
    }
    r += 1;
    ws.merge_range(r, 0, r, 5, "变化幅度 Top（按 |变化%| 降序）", &grp_fmt)
        .map_err(|e| e.to_string())?;
    r += 1;
    for (col, h) in ["量测", "图纸ID", "类型", "差额", "变化%"]
        .iter()
        .enumerate()
    {
        ws.write_with_format(r, col as u16, *h, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    r += 1;
    if summary.top_changes.is_empty() {
        ws.write_with_format(r, 0, "（无可计算百分比的变化）", &left_fmt)
            .map_err(|e| e.to_string())?;
        r += 1;
    }
    for t in &summary.top_changes {
        ws.write_with_format(r, 0, t.label.as_str(), &source_fmt)
            .map_err(|e| e.to_string())?;
        ws.write_with_format(r, 1, t.drawing_id.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws.write_with_format(r, 2, t.kind.label(), &center_fmt)
            .map_err(|e| e.to_string())?;
        match t.delta {
            Some(v) => ws
                .write_with_format(r, 3, v, &qty_fmt)
                .map_err(|e| e.to_string())?,
            None => ws
                .write_with_format(r, 3, "", &center_fmt)
                .map_err(|e| e.to_string())?,
        };
        ws.write_with_format(r, 4, t.delta_percent, &pct_fmt)
            .map_err(|e| e.to_string())?;
        r += 1;
    }
    let _ = r;

    // ---- 明细 sheet：逐条差异（列与差异记录 sheet 对齐，另加待确认列） ----
    let mut ws_detail = Worksheet::new();
    ws_detail
        .set_name(DIFF_REPORT_DETAIL_SHEET_NAME)
        .map_err(|e| e.to_string())?;
    ws_detail
        .merge_range(0, 0, 0, 16, "图纸版本对比数量差异明细", &title_fmt)
        .map_err(|e| e.to_string())?;
    ws_detail.set_row_height(0, 28).map_err(|e| e.to_string())?;
    let headers = [
        "序号",
        "记录时间",
        "量测ID",
        "图纸ID",
        "来源标签",
        "差异类型",
        "旧值",
        "新值",
        "差额",
        "变化%",
        "旧单位",
        "新单位",
        "单位变化",
        "处理状态",
        "待确认",
        "受影响行",
        "备注",
    ];
    let widths = [
        7.0, 17.0, 15.0, 10.0, 32.0, 10.0, 13.0, 13.0, 13.0, 10.0, 9.0, 9.0, 10.0, 14.0, 11.0,
        40.0, 26.0,
    ];
    for (col, (h, w)) in headers.iter().zip(widths.iter()).enumerate() {
        ws_detail
            .set_column_width(col as u16, *w)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(1, col as u16, *h, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    ws_detail.set_row_height(1, 24).map_err(|e| e.to_string())?;
    ws_detail
        .set_freeze_panes(2, 0)
        .map_err(|e| e.to_string())?;
    let mut d_row: u32 = 2;
    if rows.is_empty() {
        ws_detail
            .write_with_format(d_row, 0, "（无差异）", &left_fmt)
            .map_err(|e| e.to_string())?;
    }
    for (i, (rec, status)) in rows.iter().enumerate() {
        let pending = !rec.applied;
        ws_detail
            .write_with_format(d_row, 0, (i + 1) as i64, &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(d_row, 1, rec.recorded_at.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(d_row, 2, rec.measurement_id.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(d_row, 3, rec.drawing_id.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(d_row, 4, rec.label.as_str(), &source_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(d_row, 5, rec.kind.label(), &center_fmt)
            .map_err(|e| e.to_string())?;
        for (col, value) in [(6u16, rec.old_value), (7, rec.new_value), (8, rec.delta)] {
            match value {
                Some(v) => ws_detail
                    .write_with_format(d_row, col, v, &qty_fmt)
                    .map_err(|e| e.to_string())?,
                None => ws_detail
                    .write_with_format(d_row, col, "", &center_fmt)
                    .map_err(|e| e.to_string())?,
            };
        }
        match rec.delta_percent {
            Some(v) => ws_detail
                .write_with_format(d_row, 9, v, &pct_fmt)
                .map_err(|e| e.to_string())?,
            None => ws_detail
                .write_with_format(d_row, 9, "", &center_fmt)
                .map_err(|e| e.to_string())?,
        };
        ws_detail
            .write_with_format(
                d_row,
                10,
                rec.old_unit.as_deref().unwrap_or(""),
                &center_fmt,
            )
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(
                d_row,
                11,
                rec.new_unit.as_deref().unwrap_or(""),
                &center_fmt,
            )
            .map_err(|e| e.to_string())?;
        if rec.unit_changed {
            ws_detail
                .write_with_format(d_row, 12, "⚠ 是", &warn_fmt)
                .map_err(|e| e.to_string())?;
        } else {
            ws_detail
                .write_with_format(d_row, 12, "否", &center_fmt)
                .map_err(|e| e.to_string())?;
        }
        let state_fmt = if pending { &warn_fmt } else { &ok_fmt };
        ws_detail
            .write_with_format(d_row, 13, *status, state_fmt)
            .map_err(|e| e.to_string())?;
        if pending {
            ws_detail
                .write_with_format(d_row, 14, "⚠ 待确认", &warn_fmt)
                .map_err(|e| e.to_string())?;
        } else {
            ws_detail
                .write_with_format(d_row, 14, "—", &center_fmt)
                .map_err(|e| e.to_string())?;
        }
        ws_detail
            .write_with_format(
                d_row,
                15,
                diff_affected_rows_text(rec).as_str(),
                &source_fmt,
            )
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(d_row, 16, rec.note.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        d_row += 1;
    }

    workbook.push_worksheet(ws);
    workbook.push_worksheet(ws_detail);
    workbook
        .save(path)
        .map_err(|e| format!("保存差异报告 Excel 失败: {e}"))?;
    Ok(())
}

/// 导出共用格式（计算书逐表分页与各汇总页共用一套配色）。
struct ExportFormats {
    title: Format,
    header: Format,
    grp0: Format,
    grp1: Format,
    grp2: Format,
    left: Format,
    center: Format,
    qty: Format,
    excluded_qty: Format,
    warn: Format,
    source: Format,
    status_verified: Format,
    status_pending: Format,
    status_error: Format,
    status_formula: Format,
}

impl ExportFormats {
    fn new() -> Self {
        Self {
            title: Format::new()
                .set_bold()
                .set_font_size(14)
                .set_align(FormatAlign::Center),
            header: Format::new()
                .set_bold()
                .set_background_color(Color::RGB(0xEFF3F8))
                .set_font_color(Color::RGB(0x1E293B))
                .set_border(FormatBorder::Thin)
                .set_align(FormatAlign::Center)
                .set_align(FormatAlign::VerticalCenter),
            grp0: Format::new()
                .set_bold()
                .set_background_color(Color::RGB(0xE8EEF5))
                .set_border(FormatBorder::Thin),
            grp1: Format::new()
                .set_bold()
                .set_background_color(Color::RGB(0xF1F5FA))
                .set_border(FormatBorder::Thin),
            grp2: Format::new()
                .set_bold()
                .set_background_color(Color::RGB(0xF7F9FC))
                .set_border(FormatBorder::Thin),
            left: Format::new()
                .set_border(FormatBorder::Thin)
                .set_align(FormatAlign::Left),
            center: Format::new()
                .set_border(FormatBorder::Thin)
                .set_align(FormatAlign::Center),
            qty: Format::new()
                .set_bold()
                .set_font_color(Color::RGB(0x1D4ED8))
                .set_border(FormatBorder::Thin)
                .set_num_format("0.000")
                .set_align(FormatAlign::Right),
            // 不计入总量行工程量：灰字保留数值显示，与计入行蓝字区分（beta.7）
            excluded_qty: Format::new()
                .set_font_color(Color::RGB(0x94A3B8))
                .set_border(FormatBorder::Thin)
                .set_num_format("0.000")
                .set_align(FormatAlign::Right),
            warn: Format::new()
                .set_bold()
                .set_font_color(Color::RGB(0xB45309))
                .set_background_color(Color::RGB(0xFEF3C7))
                .set_border(FormatBorder::Thin)
                .set_align(FormatAlign::Center),
            source: Format::new()
                .set_font_color(Color::RGB(0x1E40AF))
                .set_border(FormatBorder::Thin)
                .set_align(FormatAlign::Left)
                .set_text_wrap(),
            // 核对状态列配色：已核对绿 / 待核对灰 / 手动覆盖黄 / 错误红 / 仅公式可推导蓝
            status_verified: Format::new()
                .set_font_color(Color::RGB(0x15803D))
                .set_background_color(Color::RGB(0xDCFCE7))
                .set_border(FormatBorder::Thin)
                .set_align(FormatAlign::Center),
            status_pending: Format::new()
                .set_font_color(Color::RGB(0x475569))
                .set_border(FormatBorder::Thin)
                .set_align(FormatAlign::Center),
            status_error: Format::new()
                .set_bold()
                .set_font_color(Color::RGB(0xB91C1C))
                .set_background_color(Color::RGB(0xFEE2E2))
                .set_border(FormatBorder::Thin)
                .set_align(FormatAlign::Center),
            status_formula: Format::new()
                .set_font_color(Color::RGB(0x1D4ED8))
                .set_background_color(Color::RGB(0xDBEAFE))
                .set_border(FormatBorder::Thin)
                .set_align(FormatAlign::Center),
        }
    }
}

/// 写一张计算书 sheet 页（beta.8）：只列所属计算表 `calc_sheet_id`
/// 的行，标题行明示导出范围口径 `scope_label`。Excel 公式引用只
/// 解析本页内已出现的行（跨表引用回退缓存值，数值仍为全工程求值）。
fn write_detail_sheet(
    ws_detail: &mut Worksheet,
    doc: &ProjectDoc,
    evals: &[EvalRowOutput],
    scope_label: &str,
    calc_sheet_id: &str,
    fmts: &ExportFormats,
) -> Result<(), String> {
    let title_fmt = &fmts.title;
    let header_fmt = &fmts.header;
    let grp0_fmt = &fmts.grp0;
    let grp1_fmt = &fmts.grp1;
    let grp2_fmt = &fmts.grp2;
    let left_fmt = &fmts.left;
    let center_fmt = &fmts.center;
    let qty_fmt = &fmts.qty;
    let excluded_qty_fmt = &fmts.excluded_qty;
    let warn_fmt = &fmts.warn;
    let source_fmt = &fmts.source;
    let status_verified_fmt = &fmts.status_verified;
    let status_pending_fmt = &fmts.status_pending;
    let status_error_fmt = &fmts.status_error;
    let status_formula_fmt = &fmts.status_formula;
    ws_detail
        .merge_range(
            0,
            0,
            0,
            10,
            &format!("{} - 工程量计算书（{}）", doc.project_name, scope_label),
            &title_fmt,
        )
        .map_err(|e| e.to_string())?;
    ws_detail.set_row_height(0, 28).map_err(|e| e.to_string())?;

    // beta.7 明细表加「部位」列；beta.9 与计算书列序一致
    // 编号/项目名称/部位（名称在部位前）；「人工覆盖」列
    // 改「标志」，同时标人工覆盖/不计入总量
    let headers = [
        "编号",
        "项目名称",
        "部位",
        "计算公式（含注释）",
        "单位",
        "工程量(公式)",
        "引用代码",
        "备注",
        "来源追溯",
        "标志",
        "核对状态",
    ];
    let widths = [
        11.0, 28.0, 16.0, 48.0, 8.0, 16.0, 12.0, 28.0, 32.0, 18.0, 16.0,
    ];
    for (col, (h, w)) in headers.iter().zip(widths.iter()).enumerate() {
        ws_detail
            .set_column_width(col as u16, *w)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(1, col as u16, *h, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    ws_detail.set_row_height(1, 24).map_err(|e| e.to_string())?;
    ws_detail
        .set_freeze_panes(2, 0)
        .map_err(|e| e.to_string())?;

    let mut var_cell_map: HashMap<String, String> = HashMap::new();
    for (k, v, _) in builtin_constants() {
        var_cell_map.insert(k.to_string(), format!("{v}"));
    }
    // beta.5: 注入工程参数（层高/墙厚/保温系数…），Excel 公式可引用参数名
    for (k, v) in parameter_vars(&doc.parameters) {
        var_cell_map.insert(k, format!("{v}"));
    }
    // v1.2.0: 注入图纸量测变量（如 D01_M001），使 Excel 公式可直接引用图纸来源量
    for m in &doc.measurements {
        var_cell_map.insert(m.id.clone(), format!("{}", m.raw_value));
    }

    let mut excel_row: u32 = 2;
    // 房间逐间子行在计算书附表中逐间列示，并作 Excel 大纲折叠组
    // （默认折叠、汇总行外露，可展开核对逐间明细，beta.31 C1）
    let mut detail_outline_runs: Vec<(u32, u32)> = Vec::new();
    let mut detail_run_start: Option<u32> = None;

    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        if row_sheet_id(doc, row) != calc_sheet_id {
            continue;
        }
        if is_summary_detail_row(row) {
            detail_run_start.get_or_insert(excel_row);
        } else if let Some(start) = detail_run_start.take() {
            detail_outline_runs.push((start, excel_row - 1));
        }
        let indent = "  ".repeat(row.level as usize);
        if row.kind == RowKind::Group {
            let gfmt = match row.level {
                0 => &grp0_fmt,
                1 => &grp1_fmt,
                _ => &grp2_fmt,
            };
            let xj_text = if let Some((v, _)) = ev.single_unit_sum {
                format!("XJ[{v:.3}][小计]")
            } else if !ev.group_totals.is_empty() {
                let parts: Vec<String> = ev
                    .group_totals
                    .iter()
                    .map(|(u, v)| format!("{v:.3}{u}"))
                    .collect();
                format!("小计: {}", parts.join(" | "))
            } else {
                "XJ[0][小计]".into()
            };
            // 明细表 11 列：编号/名称/部位/公式/单位/工程量/引用/
            // 备注/来源/标志/状态（beta.9 名称在部位前）
            ws_detail
                .write_with_format(excel_row, 0, ev.tree_code.as_str(), gfmt)
                .map_err(|e| e.to_string())?;
            ws_detail
                .write_with_format(excel_row, 1, &format!("{indent}{}", row.name), gfmt)
                .map_err(|e| e.to_string())?;
            ws_detail
                .write_with_format(excel_row, 2, row.location.as_str(), gfmt)
                .map_err(|e| e.to_string())?;
            ws_detail
                .write_with_format(excel_row, 3, &xj_text, gfmt)
                .map_err(|e| e.to_string())?;
            if let Some((v, ref u)) = ev.single_unit_sum {
                ws_detail
                    .write_with_format(excel_row, 4, u.as_str(), gfmt)
                    .map_err(|e| e.to_string())?;
                ws_detail
                    .write_with_format(excel_row, 5, v, gfmt)
                    .map_err(|e| e.to_string())?;
            } else {
                ws_detail
                    .write_with_format(excel_row, 4, "", gfmt)
                    .map_err(|e| e.to_string())?;
                ws_detail
                    .write_with_format(excel_row, 5, "", gfmt)
                    .map_err(|e| e.to_string())?;
            }
            ws_detail
                .write_with_format(excel_row, 6, "", gfmt)
                .map_err(|e| e.to_string())?;
            ws_detail
                .write_with_format(excel_row, 7, row.note.as_str(), gfmt)
                .map_err(|e| e.to_string())?;
            ws_detail
                .write_with_format(excel_row, 8, "", gfmt)
                .map_err(|e| e.to_string())?;
            ws_detail
                .write_with_format(excel_row, 9, "", gfmt)
                .map_err(|e| e.to_string())?;
            ws_detail
                .write_with_format(excel_row, 10, "", gfmt)
                .map_err(|e| e.to_string())?;
            ws_detail
                .set_row_height(excel_row, 22)
                .map_err(|e| e.to_string())?;
            excel_row += 1;
            continue;
        }

        let r1 = excel_row + 1;
        // 工程量列为 F（部位列插入后由 E 后移，公式引用同步）
        let e_cell = format!("F{r1}");
        ws_detail
            .write_with_format(excel_row, 0, ev.tree_code.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(excel_row, 1, &format!("{indent}{}", row.name), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(excel_row, 2, row.location.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(excel_row, 3, row.formula.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(excel_row, 4, row.unit.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;

        let mult_suffix = match ev.count_value {
            Ok(cv) if (cv - 1.0).abs() > 1e-9 => format!("*({cv})"),
            _ => String::new(),
        };
        let formula_str = match parse_formula(&row.formula) {
            Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map)
                .map(|s| format!("=ROUND(({s}){mult_suffix},{})", doc.total_decimals))
                .unwrap_or_else(|_| {
                    ev.subtotal
                        .as_ref()
                        .map(|v| format!("{v}"))
                        .unwrap_or_else(|_| "0".into())
                }),
            _ => "0".into(),
        };
        let mut f_qty = Formula::new(&formula_str);
        if let Ok(v) = ev.subtotal {
            f_qty = f_qty.set_result(format!("{v}"));
            // 分类汇总/清单总量另按导出范围汇总（summary_items_scoped /
            // bill_of_quantities_rows_scoped，只计 counts_toward_total 行）
        }
        ws_detail
            .write_with_format(
                excel_row,
                5,
                f_qty,
                if row.exclude_from_total {
                    &excluded_qty_fmt
                } else {
                    &qty_fmt
                },
            )
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(excel_row, 6, row.var_name.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_detail
            .write_with_format(excel_row, 7, row.note.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        // v1.2.0: 来源追溯列（优先可读标签，其次量测 ID 对应标签）
        let source_text = row
            .source_label
            .clone()
            .or_else(|| {
                row.source_measurement_id.as_ref().and_then(|mid| {
                    doc.measurements
                        .iter()
                        .find(|m| &m.id == mid)
                        .map(|m| format!("{} ({mid})", m.label))
                })
            })
            .or_else(|| row.source_measurement_id.clone())
            .unwrap_or_default();
        ws_detail
            .write_with_format(excel_row, 8, source_text.as_str(), &source_fmt)
            .map_err(|e| e.to_string())?;
        // 标志列（beta.7）：人工覆盖 / 不计入总量，两者可并存
        let mut flags: Vec<&str> = Vec::new();
        if row.manual_override {
            flags.push("⚠ 人工覆盖");
        }
        if row.exclude_from_total {
            flags.push("不计入总量");
        }
        if flags.is_empty() {
            ws_detail
                .write_with_format(excel_row, 9, "", &center_fmt)
                .map_err(|e| e.to_string())?;
        } else {
            ws_detail
                .write_with_format(excel_row, 9, flags.join("；").as_str(), &warn_fmt)
                .map_err(|e| e.to_string())?;
        }
        // 核对状态列：求值出错显示「错误」，人工覆盖其次，其余用存储状态；锁定加后缀
        let status = row.effective_review_status(ev.subtotal.is_err());
        let status_text = if row.locked {
            format!("{} 🔒锁定", status.label())
        } else {
            status.label().to_string()
        };
        let status_fmt = match status {
            ReviewStatus::Verified => &status_verified_fmt,
            ReviewStatus::Pending => &status_pending_fmt,
            ReviewStatus::ManualOverride => &warn_fmt,
            ReviewStatus::Error => &status_error_fmt,
            ReviewStatus::FormulaOnly => &status_formula_fmt,
        };
        ws_detail
            .write_with_format(excel_row, 10, status_text.as_str(), status_fmt)
            .map_err(|e| e.to_string())?;

        var_cell_map.insert(ev.seq_label.clone(), e_cell.clone());
        let vn = row.var_name.trim();
        if !vn.is_empty() {
            var_cell_map.insert(vn.to_string(), e_cell);
        }
        excel_row += 1;
    }
    // 逐间子行大纲折叠组（附表含逐间明细，默认折叠可展开）
    if let Some(start) = detail_run_start.take() {
        detail_outline_runs.push((start, excel_row - 1));
    }
    for (first, last) in detail_outline_runs {
        ws_detail
            .group_rows_collapsed(first, last)
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

fn export_impl(
    doc: &ProjectDoc,
    extra_diff_records: &[DiffRecord],
    path: &Path,
    sheet_id: Option<&str>,
) -> Result<(), String> {
    // 规范化多表结构（旧工程无 sheets 时建默认表、行归属写回），
    // 不改调用方 doc；口径与 effective 归属一致，量不变
    let mut owned = doc.clone();
    owned.ensure_sheets();
    let doc = &owned;
    let evals = evaluate_tree(doc);
    let mut workbook = Workbook::new();
    let scope_label = export_scope_label(doc, sheet_id);

    let fmts = ExportFormats::new();
    let title_fmt = &fmts.title;
    let header_fmt = &fmts.header;
    let left_fmt = &fmts.left;
    let center_fmt = &fmts.center;
    let qty_fmt = &fmts.qty;
    let warn_fmt = &fmts.warn;
    let source_fmt = &fmts.source;
    let status_verified_fmt = &fmts.status_verified;
    let status_pending_fmt = &fmts.status_pending;
    let status_error_fmt = &fmts.status_error;
    let status_formula_fmt = &fmts.status_formula;

    // 计算书按计算表分 sheet 页（beta.8）：页名取计算表名
    // （去重/截断/避开固定页名）；当前范围只出一页
    let calc_sheets = calc_sheets_for_export(doc, sheet_id);
    let mut used_sheet_names: HashSet<String> = [
        SUMMARY_SHEET_NAME,
        BILL_SHEET_NAME,
        PARAMETER_SHEET_NAME,
        AUDIT_SHEET_NAME,
        DIFF_SHEET_NAME,
    ]
    .iter()
    .map(|name| name.to_lowercase())
    .collect();
    let mut detail_sheets: Vec<Worksheet> = Vec::new();
    for (calc_id, calc_name) in &calc_sheets {
        let mut ws_detail = Worksheet::new();
        ws_detail
            .set_name(&excel_sheet_name(calc_name, &mut used_sheet_names))
            .map_err(|e| e.to_string())?;
        let detail_scope_label = if sheet_id.is_some() || calc_sheets.len() == 1 {
            scope_label.clone()
        } else {
            format!("全部工程总表（所有计算表）· 计算表：{calc_name}")
        };
        write_detail_sheet(
            &mut ws_detail,
            doc,
            &evals,
            &detail_scope_label,
            calc_id,
            &fmts,
        )?;
        detail_sheets.push(ws_detail);
    }
    let summary_items = summary_items_scoped(doc, &evals, sheet_id);
    let mut ws_summary = Worksheet::new();
    ws_summary
        .set_name(SUMMARY_SHEET_NAME)
        .map_err(|e| e.to_string())?;
    let mut ws_bill = Worksheet::new();
    ws_bill
        .set_name(BILL_SHEET_NAME)
        .map_err(|e| e.to_string())?;
    let mut ws_params = Worksheet::new();
    ws_params
        .set_name(PARAMETER_SHEET_NAME)
        .map_err(|e| e.to_string())?;
    let mut ws_audit = Worksheet::new();
    ws_audit
        .set_name(AUDIT_SHEET_NAME)
        .map_err(|e| e.to_string())?;
    let mut ws_diff = Worksheet::new();
    ws_diff
        .set_name(DIFF_SHEET_NAME)
        .map_err(|e| e.to_string())?;

    ws_summary
        .merge_range(
            0,
            0,
            0,
            4,
            &format!("{} - 工程量分类汇总表（{}）", doc.project_name, scope_label),
            &title_fmt,
        )
        .map_err(|e| e.to_string())?;
    // beta.6 待指认明示（Hardy 评审 2）：标题下警告行，
    // 合计含待指认量不得静默。beta.7 同行并列不计入总量明示：
    // 勾「不计入总量」的明细行未进下列合计，须明示行数防误读
    // 为漏算（行量见计算书明细「标志」列）
    let excluded_row_count = doc
        .rows
        .iter()
        .filter(|r| {
            r.kind == RowKind::Item && r.exclude_from_total && row_in_scope(doc, r, sheet_id)
        })
        .count();
    let mut warnings: Vec<String> = Vec::new();
    // 待指认警告按范围过滤：当前表导出不得把他表待指认量算进本表合计
    let unassigned_totals = if sheet_id.is_none() {
        unassigned_material_totals_with_evals(doc, &evals)
    } else {
        let mut scoped_doc = doc.clone();
        scoped_doc.rows.retain(|r| row_in_scope(doc, r, sheet_id));
        let scoped_evals: Vec<EvalRowOutput> = doc
            .rows
            .iter()
            .zip(evals.iter())
            .filter(|(r, _)| row_in_scope(doc, r, sheet_id))
            .map(|(_, e)| e.clone())
            .collect();
        unassigned_material_totals_with_evals(&scoped_doc, &scoped_evals)
    };
    if let Some(w) = unassigned_material_warning(&unassigned_totals) {
        warnings.push(w);
    }
    if excluded_row_count > 0 {
        warnings.push(format!(
            "含不计入总量行 {excluded_row_count} 行（行量见计算书明细，未计入下列合计）"
        ));
    }
    let pending_warning = if warnings.is_empty() {
        None
    } else {
        Some(warnings.join("；"))
    };
    let summary_header_row: u32 = if let Some(warn) = &pending_warning {
        ws_summary
            .merge_range(1, 0, 1, 4, warn, &warn_fmt)
            .map_err(|e| e.to_string())?;
        2
    } else {
        1
    };
    for (col, (h, w)) in ["序号", "专业", "项目名称", "合计工程量", "单位"]
        .iter()
        .zip([8.0, 12.0, 32.0, 18.0, 10.0].iter())
        .enumerate()
    {
        ws_summary
            .set_column_width(col as u16, *w)
            .map_err(|e| e.to_string())?;
        ws_summary
            .write_with_format(summary_header_row, col as u16, *h, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    let mut s_row: u32 = summary_header_row + 1;
    for (idx, ((spec, name, unit), pre_sum)) in summary_items.iter().enumerate() {
        ws_summary
            .write_with_format(s_row, 0, (idx + 1) as i64, &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_summary
            .write_with_format(s_row, 1, spec.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_summary
            .write_with_format(s_row, 2, name.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_summary
            .write_with_format(s_row, 3, *pre_sum, &qty_fmt)
            .map_err(|e| e.to_string())?;
        ws_summary
            .write_with_format(s_row, 4, unit.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        s_row += 1;
    }

    // ---- beta.5 清单格式 sheet（与计算书并存）：序号/项目编码/名称/特征/单位/工程量 ----
    ws_bill
        .merge_range(
            0,
            0,
            0,
            5,
            &format!("{} - 工程量清单（{}）", doc.project_name, scope_label),
            &title_fmt,
        )
        .map_err(|e| e.to_string())?;
    ws_bill.set_row_height(0, 28).map_err(|e| e.to_string())?;
    let bill_header_row: u32 = if let Some(warn) = &pending_warning {
        ws_bill
            .merge_range(1, 0, 1, 5, warn, &warn_fmt)
            .map_err(|e| e.to_string())?;
        2
    } else {
        1
    };
    for (col, (h, w)) in ["序号", "项目编码", "项目名称", "项目特征", "单位", "工程量"]
        .iter()
        .zip([8.0, 16.0, 30.0, 44.0, 10.0, 16.0].iter())
        .enumerate()
    {
        ws_bill
            .set_column_width(col as u16, *w)
            .map_err(|e| e.to_string())?;
        ws_bill
            .write_with_format(bill_header_row, col as u16, *h, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    ws_bill
        .set_row_height(bill_header_row, 24)
        .map_err(|e| e.to_string())?;
    ws_bill
        .set_freeze_panes(bill_header_row + 1, 0)
        .map_err(|e| e.to_string())?;
    let mut b_row: u32 = bill_header_row + 1;
    for bill in bill_of_quantities_rows_scoped(doc, sheet_id) {
        ws_bill
            .write_with_format(b_row, 0, bill.seq as i64, &center_fmt)
            .map_err(|e| e.to_string())?;
        // 项目编码按文本写，保留前导零
        ws_bill
            .write_with_format(b_row, 1, bill.item_code.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_bill
            .write_with_format(b_row, 2, bill.item_name.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_bill
            .write_with_format(b_row, 3, bill.item_feature.as_str(), &source_fmt)
            .map_err(|e| e.to_string())?;
        ws_bill
            .write_with_format(b_row, 4, bill.unit.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_bill
            .write_with_format(b_row, 5, bill.quantity, &qty_fmt)
            .map_err(|e| e.to_string())?;
        b_row += 1;
    }

    // ---- beta.5 工程参数表 sheet：公式引用参数的来源可审计 ----
    ws_params
        .merge_range(
            0,
            0,
            0,
            4,
            &format!("{} - 工程参数表", doc.project_name),
            &title_fmt,
        )
        .map_err(|e| e.to_string())?;
    ws_params.set_row_height(0, 28).map_err(|e| e.to_string())?;
    for (col, (h, w)) in ["参数名（公式变量）", "值", "单位", "分组", "说明"]
        .iter()
        .zip([22.0, 14.0, 10.0, 14.0, 52.0].iter())
        .enumerate()
    {
        ws_params
            .set_column_width(col as u16, *w)
            .map_err(|e| e.to_string())?;
        ws_params
            .write_with_format(1, col as u16, *h, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    ws_params
        .set_freeze_panes(2, 0)
        .map_err(|e| e.to_string())?;
    let mut p_row: u32 = 2;
    if doc.parameters.is_empty() {
        ws_params
            .write_with_format(
                p_row,
                0,
                "（未设置工程参数，公式中的层高/墙厚等需在参数表维护）",
                &left_fmt,
            )
            .map_err(|e| e.to_string())?;
    }
    for param in &doc.parameters {
        ws_params
            .write_with_format(p_row, 0, param.name.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_params
            .write_with_format(p_row, 1, param.value, &qty_fmt)
            .map_err(|e| e.to_string())?;
        ws_params
            .write_with_format(p_row, 2, param.unit.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_params
            .write_with_format(p_row, 3, param.group.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_params
            .write_with_format(p_row, 4, param.note.as_str(), &source_fmt)
            .map_err(|e| e.to_string())?;
        p_row += 1;
    }

    // ---- beta.6 审计表 sheet：逐明细行来源/状态/覆盖/锁定/公式/工程量 ----
    ws_audit
        .merge_range(
            0,
            0,
            0,
            21,
            &format!("{} - 审计表（{}）", doc.project_name, scope_label),
            &title_fmt,
        )
        .map_err(|e| e.to_string())?;
    ws_audit.set_row_height(0, 28).map_err(|e| e.to_string())?;
    let audit_headers = [
        "序号",
        "编号",
        "项目名称",
        "专业",
        "来源标签",
        "来源量测ID",
        "核对状态",
        "人工覆盖",
        "覆盖原因",
        "锁定",
        "计算公式",
        "系数",
        "单位",
        "工程量",
        "备注",
        "规则版本",
        "参数快照",
        "更新时间",
        "核对时间",
        // beta.7 追加：部位与计入总量标志（追加在尾部不扰动既有列序）
        "部位",
        "计入总量",
        // beta.8 追加：所属计算表
        "计算表",
    ];
    let audit_widths = [
        7.0, 11.0, 26.0, 9.0, 34.0, 15.0, 15.0, 11.0, 30.0, 10.0, 44.0, 10.0, 9.0, 15.0, 26.0,
        11.0, 30.0, 17.0, 17.0, 16.0, 16.0, 18.0,
    ];
    for (col, (h, w)) in audit_headers.iter().zip(audit_widths.iter()).enumerate() {
        ws_audit
            .set_column_width(col as u16, *w)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(1, col as u16, *h, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    ws_audit.set_row_height(1, 24).map_err(|e| e.to_string())?;
    ws_audit.set_freeze_panes(2, 0).map_err(|e| e.to_string())?;
    let audit = audit_rows_scoped(doc, sheet_id);
    let mut a_row: u32 = 2;
    if audit.is_empty() {
        ws_audit
            .write_with_format(a_row, 0, "（暂无明细计算行）", &left_fmt)
            .map_err(|e| e.to_string())?;
    }
    for r in &audit {
        ws_audit
            .write_with_format(a_row, 0, r.seq as i64, &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 1, r.tree_code.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 2, r.name.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 3, r.specialty.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 4, r.source_label.as_str(), &source_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 5, r.source_measurement_id.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        let status_fmt = match r.review_status {
            ReviewStatus::Verified => &status_verified_fmt,
            ReviewStatus::Pending => &status_pending_fmt,
            ReviewStatus::ManualOverride => &warn_fmt,
            ReviewStatus::Error => &status_error_fmt,
            ReviewStatus::FormulaOnly => &status_formula_fmt,
        };
        ws_audit
            .write_with_format(a_row, 6, r.review_status.label(), status_fmt)
            .map_err(|e| e.to_string())?;
        if r.manual_override {
            ws_audit
                .write_with_format(a_row, 7, "⚠ 是", &warn_fmt)
                .map_err(|e| e.to_string())?;
        } else {
            ws_audit
                .write_with_format(a_row, 7, "否", &center_fmt)
                .map_err(|e| e.to_string())?;
        }
        ws_audit
            .write_with_format(a_row, 8, r.override_reason.as_str(), &source_fmt)
            .map_err(|e| e.to_string())?;
        if r.locked {
            ws_audit
                .write_with_format(a_row, 9, "🔒 是", &warn_fmt)
                .map_err(|e| e.to_string())?;
        } else {
            ws_audit
                .write_with_format(a_row, 9, "否", &center_fmt)
                .map_err(|e| e.to_string())?;
        }
        ws_audit
            .write_with_format(a_row, 10, r.formula.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 11, r.count_expr.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 12, r.unit.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        match (r.quantity, &r.error) {
            (Some(v), _) => ws_audit
                .write_with_format(a_row, 13, v, &qty_fmt)
                .map_err(|e| e.to_string())?,
            (None, Some(e)) => ws_audit
                .write_with_format(a_row, 13, format!("错误: {e}").as_str(), &status_error_fmt)
                .map_err(|e| e.to_string())?,
            (None, None) => ws_audit
                .write_with_format(a_row, 13, "", &center_fmt)
                .map_err(|e| e.to_string())?,
        };
        ws_audit
            .write_with_format(a_row, 14, r.note.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        // 逐笔行审计留痕：规则版本/参数快照/更新/核对时间，无段行留空
        ws_audit
            .write_with_format(a_row, 15, r.rule_version.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 16, r.param_snapshot.as_str(), &source_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 17, r.updated_at.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 18, r.verified_at.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_audit
            .write_with_format(a_row, 19, r.location.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        if r.exclude_from_total {
            ws_audit
                .write_with_format(a_row, 20, "否·不计入总量", &warn_fmt)
                .map_err(|e| e.to_string())?;
        } else {
            ws_audit
                .write_with_format(a_row, 20, "是", &center_fmt)
                .map_err(|e| e.to_string())?;
        }
        ws_audit
            .write_with_format(a_row, 21, r.sheet_name.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        a_row += 1;
    }

    // ---- beta.6 差异记录 sheet：重导差异旧值/新值/差额/处理状态/受影响行 ----
    ws_diff
        .merge_range(
            0,
            0,
            0,
            15,
            &format!("{} - 差异记录（图纸重导）", doc.project_name),
            &title_fmt,
        )
        .map_err(|e| e.to_string())?;
    ws_diff.set_row_height(0, 28).map_err(|e| e.to_string())?;
    let diff_headers = [
        "序号",
        "记录时间",
        "量测ID",
        "图纸ID",
        "来源标签",
        "差异类型",
        "旧值",
        "新值",
        "差额",
        "变化%",
        "旧单位",
        "新单位",
        "单位变化",
        "处理状态",
        "受影响行",
        "备注",
    ];
    let diff_widths = [
        7.0, 17.0, 15.0, 10.0, 32.0, 10.0, 13.0, 13.0, 13.0, 10.0, 9.0, 9.0, 10.0, 14.0, 40.0, 26.0,
    ];
    for (col, (h, w)) in diff_headers.iter().zip(diff_widths.iter()).enumerate() {
        ws_diff
            .set_column_width(col as u16, *w)
            .map_err(|e| e.to_string())?;
        ws_diff
            .write_with_format(1, col as u16, *h, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    ws_diff.set_row_height(1, 24).map_err(|e| e.to_string())?;
    ws_diff.set_freeze_panes(2, 0).map_err(|e| e.to_string())?;
    let pct_fmt = Format::new()
        .set_border(FormatBorder::Thin)
        .set_num_format("0.00")
        .set_align(FormatAlign::Right);
    let records: Vec<&DiffRecord> = doc
        .diff_records
        .iter()
        .chain(extra_diff_records.iter())
        .collect();
    let mut d_row: u32 = 2;
    if records.is_empty() {
        ws_diff
            .write_with_format(d_row, 0, "（暂无重导差异记录）", &left_fmt)
            .map_err(|e| e.to_string())?;
    }
    for (i, rec) in records.iter().enumerate() {
        ws_diff
            .write_with_format(d_row, 0, (i + 1) as i64, &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_diff
            .write_with_format(d_row, 1, rec.recorded_at.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_diff
            .write_with_format(d_row, 2, rec.measurement_id.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_diff
            .write_with_format(d_row, 3, rec.drawing_id.as_str(), &center_fmt)
            .map_err(|e| e.to_string())?;
        ws_diff
            .write_with_format(d_row, 4, rec.label.as_str(), &source_fmt)
            .map_err(|e| e.to_string())?;
        ws_diff
            .write_with_format(d_row, 5, rec.kind.label(), &center_fmt)
            .map_err(|e| e.to_string())?;
        for (col, value) in [(6u16, rec.old_value), (7, rec.new_value), (8, rec.delta)] {
            match value {
                Some(v) => ws_diff
                    .write_with_format(d_row, col, v, &qty_fmt)
                    .map_err(|e| e.to_string())?,
                None => ws_diff
                    .write_with_format(d_row, col, "", &center_fmt)
                    .map_err(|e| e.to_string())?,
            };
        }
        match rec.delta_percent {
            Some(v) => ws_diff
                .write_with_format(d_row, 9, v, &pct_fmt)
                .map_err(|e| e.to_string())?,
            None => ws_diff
                .write_with_format(d_row, 9, "", &center_fmt)
                .map_err(|e| e.to_string())?,
        };
        ws_diff
            .write_with_format(
                d_row,
                10,
                rec.old_unit.as_deref().unwrap_or(""),
                &center_fmt,
            )
            .map_err(|e| e.to_string())?;
        ws_diff
            .write_with_format(
                d_row,
                11,
                rec.new_unit.as_deref().unwrap_or(""),
                &center_fmt,
            )
            .map_err(|e| e.to_string())?;
        if rec.unit_changed {
            ws_diff
                .write_with_format(d_row, 12, "⚠ 是", &warn_fmt)
                .map_err(|e| e.to_string())?;
        } else {
            ws_diff
                .write_with_format(d_row, 12, "否", &center_fmt)
                .map_err(|e| e.to_string())?;
        }
        let state_fmt = if rec.applied {
            &status_verified_fmt
        } else {
            &warn_fmt
        };
        ws_diff
            .write_with_format(d_row, 13, rec.status_label(), state_fmt)
            .map_err(|e| e.to_string())?;
        ws_diff
            .write_with_format(
                d_row,
                14,
                diff_affected_rows_text(rec).as_str(),
                &source_fmt,
            )
            .map_err(|e| e.to_string())?;
        ws_diff
            .write_with_format(d_row, 15, rec.note.as_str(), &left_fmt)
            .map_err(|e| e.to_string())?;
        d_row += 1;
    }

    for ws_detail in detail_sheets {
        workbook.push_worksheet(ws_detail);
    }
    workbook.push_worksheet(ws_bill);
    workbook.push_worksheet(ws_summary);
    workbook.push_worksheet(ws_params);
    workbook.push_worksheet(ws_audit);
    workbook.push_worksheet(ws_diff);
    workbook
        .save(path)
        .map_err(|e| format!("保存 Excel 失败: {e}"))?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use gcsp_core::{CalcRow, MeasureKind, MeasurementRecord, Specialty};

    #[test]
    fn export_with_source_and_measurement_var() {
        let meas = MeasurementRecord {
            id: "D01_M001".into(),
            drawing_id: "D01".into(),
            layer: "ROOM".into(),
            kind: MeasureKind::Area,
            raw_value: 22.68,
            unit: "m²".into(),
            label: "D01 / ROOM / 闭合#1 / 面积".into(),
        };
        let mut row = CalcRow::item_from_measurement(
            1,
            Specialty::Decoration,
            "房间地面",
            "D01_M001[面积]",
            "m²",
            "图纸关联",
            &meas,
        );
        row.manual_override = true;
        row.locked = true; // 核对状态列应显示 手动覆盖 🔒锁定
        let doc = ProjectDoc {
            schema_version: 2,
            project_name: "测试工程".into(),
            expr_decimals: 4,
            total_decimals: 3,
            rows: vec![CalcRow::group(0, Specialty::Decoration, "装修"), row],
            drawings: Vec::new(),
            measurements: vec![meas],
            mappings: Vec::new(),
            custom_templates: Vec::new(),
            parameters: gcsp_core::default_parameters(),
            diff_records: Vec::new(),
            layer_assignments: Vec::new(),
            sheets: Vec::new(),
            folders: Vec::new(),
            active_sheet_id: String::new(),
        };
        let path = std::env::temp_dir().join("gcsp_export_test_v120.xlsx");
        export_to_xlsx(&doc, &path).expect("export should succeed");
        let bytes = std::fs::read(&path).expect("xlsx exists");
        assert!(bytes.len() > 1000);
    }

    #[test]
    fn bill_rows_aggregate_and_export_with_params() {
        let mut wall1 = CalcRow::item(
            2,
            Specialty::Civil,
            "",
            "砌体墙",
            "42*层高*墙厚",
            "1",
            "m³",
            "备注特征",
        );
        wall1.item_code = "010401001001".into();
        wall1.item_feature = "240厚页岩砖".into();
        wall1.floor = "一层".into();
        let mut wall2 = CalcRow::item(
            2,
            Specialty::Civil,
            "",
            "砌体墙",
            "10*层高*墙厚",
            "1",
            "m³",
            "",
        );
        wall2.item_code = "010401001001".into();
        wall2.item_feature = "240厚页岩砖".into();
        wall2.floor = "二层".into();
        let ground = CalcRow::item(
            2,
            Specialty::Decoration,
            "",
            "客厅地面",
            "22.68",
            "1",
            "m²",
            "地砖",
        );
        let doc = ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "土建"),
                wall1,
                wall2,
                ground,
            ],
            parameters: gcsp_core::default_parameters(),
            ..Default::default()
        };
        let bill = bill_of_quantities_rows(&doc);
        assert_eq!(bill.len(), 2);
        let wall = bill.iter().find(|b| b.item_code == "010401001001").unwrap();
        assert_eq!(wall.item_name, "砌体墙");
        assert_eq!(wall.item_feature, "240厚页岩砖");
        assert_eq!(wall.unit, "m³");
        // (42+10)*3*0.24 = 37.44，跨楼层同清单项合并
        assert!((wall.quantity - 37.44).abs() < 1e-9, "{}", wall.quantity);
        assert_eq!(wall.row_count, 2);
        // 未填编码/特征：编码空串不编造，特征回退备注
        let g = bill.iter().find(|b| b.item_name == "客厅地面").unwrap();
        assert_eq!(g.item_code, "");
        assert_eq!(g.item_feature, "地砖");
        assert_eq!(bill[0].seq, 1);

        let path = std::env::temp_dir().join("gcsp_export_bill_test.xlsx");
        export_to_xlsx(&doc, &path).expect("export with bill sheet");
        let bytes = std::fs::read(&path).expect("xlsx exists");
        assert!(bytes.len() > 1000);
        // xlsx 为 zip：sheet 文件名在本地文件头中明文出现，6 个 sheet 应齐全
        // （计算书/清单/分类汇总/工程参数/审计表/差异记录）
        let text = String::from_utf8_lossy(&bytes);
        for sheet in [
            "sheet1.xml",
            "sheet2.xml",
            "sheet3.xml",
            "sheet4.xml",
            "sheet5.xml",
            "sheet6.xml",
        ] {
            assert!(text.contains(sheet), "missing {sheet}");
        }
    }

    #[test]
    fn bill_and_summary_keep_tang_m3_m2_separate() {
        use gcsp_core::door_window::{
            DoorWindowInput, DoorWindowKind, DoorWindowOptions, build_door_window_rows,
        };
        // 门窗按规格樘（两规格两行）、墙 m³、墙面抹灰 m²：清单不得混加
        let mut rows = vec![CalcRow::group(0, Specialty::Civil, "土建")];
        rows.extend(
            build_door_window_rows(
                1,
                &[
                    DoorWindowInput::new(DoorWindowKind::Door, 0.9).with_count(3),
                    DoorWindowInput::new(DoorWindowKind::Door, 1.0).with_count(2),
                    DoorWindowInput::new(DoorWindowKind::Window, 1.5).with_count(4),
                ],
                &DoorWindowOptions::default(),
            )
            .unwrap(),
        );
        rows.push(
            CalcRow::item(
                1,
                Specialty::Civil,
                "",
                "砌体墙",
                "42*层高*墙厚",
                "1",
                "m³",
                "",
            )
            .with_item_feature("墙按体积 m³ 结算，扣门窗洞口面积"),
        );
        rows.push(
            CalcRow::item(
                1,
                Specialty::Decoration,
                "",
                "墙面抹灰（墙面面积）",
                "100",
                "1",
                "m²",
                "",
            )
            .with_item_feature("墙面抹灰按面积 m² 结算"),
        );
        let doc = ProjectDoc {
            rows,
            parameters: gcsp_core::default_parameters(),
            ..Default::default()
        };
        let bill = bill_of_quantities_rows(&doc);
        assert_eq!(bill.len(), 5, "{bill:?}");
        let door900 = bill.iter().find(|b| b.item_name == "门 900×2100").unwrap();
        assert_eq!(door900.unit, "樘");
        assert_eq!(door900.quantity, 3.0);
        assert!(door900.item_feature.contains("规格900×2100mm"));
        assert!(door900.item_feature.contains("按樘计量"));
        let door1000 = bill.iter().find(|b| b.item_name == "门 1000×2100").unwrap();
        assert_eq!((door1000.unit.as_str(), door1000.quantity), ("樘", 2.0));
        let win = bill.iter().find(|b| b.item_name == "窗 1500×1500").unwrap();
        assert_eq!((win.unit.as_str(), win.quantity), ("樘", 4.0));
        let wall = bill.iter().find(|b| b.item_name == "砌体墙").unwrap();
        assert_eq!(wall.unit, "m³");
        assert!((wall.quantity - 30.24).abs() < 1e-9, "42*3*0.24");
        let plaster = bill.iter().find(|b| b.item_name.contains("抹灰")).unwrap();
        assert_eq!((plaster.unit.as_str(), plaster.quantity), ("m²", 100.0));
        // 汇总按专业+单位：樘与 m³/m² 分开合计
        let summary = gcsp_core::summarize_by_specialty(&doc);
        let tang: f64 = summary
            .iter()
            .filter(|e| e.unit == "樘")
            .map(|e| e.quantity)
            .sum();
        assert_eq!(tang, 9.0);
        assert!(summary.iter().any(|e| e.unit == "m³"));
        assert!(summary.iter().any(|e| e.unit == "m²"));

        // xlsx 清单/汇总 sheet 实际写出樘与规格名
        let path = std::env::temp_dir().join("gcsp_export_tang_test.xlsx");
        export_to_xlsx(&doc, &path).expect("export with door/window specs");
        let strings = xlsx_entry_text(&path, "xl/sharedStrings.xml");
        for expected in ["门 900×2100", "樘", "m³", "m²"] {
            assert!(strings.contains(expected), "sharedStrings 缺 {expected}");
        }
    }

    #[test]
    fn audit_rows_and_diff_sheet_export() {
        use gcsp_core::{DiffKind, apply_measurement_diff_at};
        let meas = MeasurementRecord {
            id: "D01_M001".into(),
            drawing_id: "D01".into(),
            layer: "ROOM".into(),
            kind: MeasureKind::Area,
            raw_value: 22.68,
            unit: "m²".into(),
            label: "D01 / ROOM / 闭合#1 / 面积".into(),
        };
        let mut auto = CalcRow::item_from_measurement(
            1,
            Specialty::Decoration,
            "房间地面",
            "D01_M001[面积]",
            "m²",
            "",
            &meas,
        );
        auto.review_status = ReviewStatus::Verified;
        let mut manual = CalcRow::item(1, Specialty::Civil, "", "签证墙", "10*0.24", "2", "m³", "");
        manual.mark_manual_override("按现场签证单 QZ-01");
        manual.locked = true;
        let bad = CalcRow::item(
            1,
            Specialty::Civil,
            "",
            "坏行",
            "不存在变量*2",
            "1",
            "m³",
            "",
        );
        let mut doc = ProjectDoc {
            rows: vec![
                CalcRow::group(0, Specialty::Decoration, "装修"),
                auto,
                manual,
                bad,
            ],
            measurements: vec![meas.clone()],
            parameters: gcsp_core::default_parameters(),
            ..Default::default()
        };

        // 审计数据：分组行不入表，来源/状态/覆盖/锁定/公式/工程量齐全
        let audit = audit_rows(&doc);
        assert_eq!(audit.len(), 3);
        assert_eq!(audit[0].source_label, "D01 / ROOM / 闭合#1 / 面积");
        assert_eq!(audit[0].source_measurement_id, "D01_M001");
        assert_eq!(audit[0].review_status, ReviewStatus::Verified);
        assert!(!audit[0].manual_override && !audit[0].locked);
        assert_eq!(audit[0].quantity, Some(22.68));
        // 无段行：规则版本/参数快照/更新/核对时间留空
        assert_eq!(audit[0].rule_version, "");
        assert_eq!(audit[0].param_snapshot, "");
        assert_eq!(audit[0].updated_at, "");
        assert_eq!(audit[0].verified_at, "");
        assert_eq!(audit[1].source_label, "");
        assert_eq!(audit[1].review_status, ReviewStatus::ManualOverride);
        assert!(audit[1].manual_override && audit[1].locked);
        assert_eq!(audit[1].override_reason, "按现场签证单 QZ-01");
        assert_eq!(audit[1].formula, "10*0.24");
        assert_eq!(audit[1].count_expr, "2");
        assert_eq!(audit[1].quantity, Some(4.8));
        assert_eq!(audit[2].review_status, ReviewStatus::Error);
        assert_eq!(audit[2].quantity, None);
        assert!(audit[2].error.is_some());

        // 重导：量测变化自动生效并写入 diff_records，导出含差异记录 sheet
        let mut new_meas = meas.clone();
        new_meas.raw_value = 25.0;
        let diffs = apply_measurement_diff_at(&mut doc, &[new_meas], "2026-12-25 10:30");
        assert_eq!(diffs.len(), 1);
        assert_eq!(doc.diff_records.len(), 1);
        let rec = &doc.diff_records[0];
        assert_eq!(rec.kind, DiffKind::Changed);
        assert!(rec.applied);
        assert_eq!(diff_affected_rows_text(rec), "行2 房间地面");

        let path = std::env::temp_dir().join("gcsp_export_audit_diff_test.xlsx");
        export_to_xlsx(&doc, &path).expect("export with audit/diff sheets");
        let bytes = std::fs::read(&path).expect("xlsx exists");
        let text = String::from_utf8_lossy(&bytes);
        for sheet in ["sheet5.xml", "sheet6.xml"] {
            assert!(text.contains(sheet), "missing {sheet}");
        }

        // 瞬时差异也可直接导出（未持久化时追加到差异记录 sheet）
        let path2 = std::env::temp_dir().join("gcsp_export_with_diffs_test.xlsx");
        export_to_xlsx_with_diffs(&doc, &diffs, &path2).expect("export with transient diffs");
        assert!(std::fs::metadata(&path2).unwrap().len() > 1000);

        // 空工程：审计/差异 sheet 仍生成（占位行），不报错
        let empty = ProjectDoc::default();
        let path3 = std::env::temp_dir().join("gcsp_export_empty_audit_test.xlsx");
        export_to_xlsx(&empty, &path3).expect("export empty doc");
        assert!(std::fs::metadata(&path3).unwrap().len() > 1000);
    }

    #[test]
    fn room_summary_bill_and_detail_appendix_no_double_count() {
        // beta.31 C1+C3 端到端：自动算量（金样墙+两间房）→ 导出
        // 清单只计地面/踢脚线/墙面汇总与砌体 m³、抹灰 m² 分开；
        // 计算书/审计表附表含逐间明细子行，计算书中大纲折叠
        use gcsp_core::door_window::DoorWindowKind;
        use gcsp_core::{
            AutoDoorWindowInput, AutoRoomInput, AutoTakeoffInput, AutoTakeoffParams, AutoWallInput,
            apply_auto_takeoff,
        };
        let input = AutoTakeoffInput {
            params: AutoTakeoffParams {
                drawing_id: "D01".into(),
                storey_height_m: 3.0,
                default_wall_thickness_m: 0.24,
                ..AutoTakeoffParams::default()
            },
            walls: vec![
                AutoWallInput::new(8.0, 0.24),
                AutoWallInput::new(8.0, 0.24),
                AutoWallInput::new(6.0, 0.24),
                AutoWallInput::new(6.0, 0.24),
                AutoWallInput::new(5.76, 0.24),
            ],
            door_windows: vec![
                AutoDoorWindowInput::new(DoorWindowKind::Door, 0.9, 2.1, 1),
                AutoDoorWindowInput::new(DoorWindowKind::Window, 1.5, 1.5, 1),
            ],
            rooms: vec![
                AutoRoomInput {
                    door_width_total_m: 0.9,
                    opening_area_m2: 1.89,
                    ..AutoRoomInput::new("客厅", 24.0, 20.0)
                },
                AutoRoomInput {
                    door_width_total_m: 0.9,
                    opening_area_m2: 1.5,
                    ..AutoRoomInput::new("卧室", 15.0, 16.0)
                },
            ],
            ..AutoTakeoffInput::default()
        };
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &input).unwrap();

        let bill = bill_of_quantities_rows(&doc);
        let bill_qty = |name: &str| {
            bill.iter()
                .find(|b| b.item_name == name)
                .unwrap_or_else(|| panic!("清单缺 {name}：{bill:?}"))
        };
        // 砌体 m³ 金样、抹灰 m² 单独（beta.33 A1 有房间只计一面 97.14，室内面在墙面汇总）、房间三类汇总 m²
        assert_eq!(bill_qty("240厚 砌体墙").unit, "m³");
        assert!((bill_qty("240厚 砌体墙").quantity - 23.314).abs() < 0.01);
        assert_eq!(bill_qty("240厚 墙面抹灰（单面）").unit, "m²");
        assert!((bill_qty("240厚 墙面抹灰（单面）").quantity - 97.14).abs() < 0.01);
        assert!((bill_qty("地面汇总").quantity - 39.0).abs() < 1e-9);
        assert!((bill_qty("踢脚线汇总").quantity - 3.42).abs() < 1e-9);
        assert!((bill_qty("墙面汇总").quantity - 104.61).abs() < 1e-9);
        assert!(
            !bill
                .iter()
                .any(|b| b.item_name.starts_with("客厅") || b.item_name.starts_with("卧室")),
            "逐间子行不得入清单（防双计）：{bill:?}"
        );

        // 审计表附表含逐间明细子行与汇总行
        let audit = audit_rows(&doc);
        for name in ["客厅地面", "卧室地面", "客厅墙面", "地面汇总", "墙面汇总"]
        {
            assert!(audit.iter().any(|a| a.name == name), "审计表缺 {name}");
        }

        // xlsx：共享字符串含逐间明细与汇总，计算书 sheet 有大纲折叠组
        let path = std::env::temp_dir().join("gcsp_export_room_summary_test.xlsx");
        export_to_xlsx(&doc, &path).expect("export room summary");
        let strings = xlsx_entry_text(&path, "xl/sharedStrings.xml");
        for expected in [
            "客厅地面",
            "卧室墙面",
            "地面汇总",
            "墙体抹灰工程",
            "砌体工程",
        ] {
            assert!(strings.contains(expected), "sharedStrings 缺 {expected}");
        }
        let sheet1 = xlsx_entry_text(&path, "xl/worksheets/sheet1.xml");
        assert!(
            sheet1.contains("outlineLevel=\"1\""),
            "计算书逐间子行应有大纲分组：{sheet1:.500}"
        );
    }

    #[test]
    fn segment_manual_split_excel_pdf_quantities_consistent() {
        // F：逐段人工扣减/拆分叶段行在 core 求值、审计表、
        // 清单、Excel（计算书公式缓存值+清单数值+审计数值）
        // 与 PDF（清单量+明细结果文本）中数值一致（3 位小数）。
        use gcsp_core::{
            AutoTakeoffInput, AutoTakeoffParams, AutoWallInput, ManualDeductionKind,
            apply_auto_takeoff, evaluate_tree,
        };
        let walls = vec![
            AutoWallInput::new(3.7, 0.24)
                .with_segment("W001a", Some((0.0, 0.0)), Some((3700.0, 0.0)))
                .with_split_parent("W001")
                .with_confirmed(true)
                .with_opening_deduction_complete(true)
                .with_manual_deduction_typed(0.123, ManualDeductionKind::Other, "QZ-1", "签证扣减"),
            AutoWallInput::new(2.3, 0.24)
                .with_segment("W001b", Some((3700.0, 0.0)), Some((6000.0, 0.0)))
                .with_split_parent("W001")
                .with_confirmed(true)
                .with_opening_deduction_complete(true)
                .with_manual_deduction_typed(0.045, ManualDeductionKind::Other, "QZ-2", "签证扣减"),
            AutoWallInput::new(5.1, 0.24)
                .with_segment("W002", Some((0.0, 4000.0)), Some((5100.0, 4000.0)))
                .with_confirmed(true)
                .with_opening_deduction_m3(0.4536)
                .with_opening_deduction_complete(true)
                .with_manual_deduction_typed(0.07, ManualDeductionKind::Other, "QZ-3", "签证扣减"),
        ];
        let input = AutoTakeoffInput {
            params: AutoTakeoffParams {
                storey_height_confirmed: true,
                include_wall_plaster: false,
                ..AutoTakeoffParams::default()
            },
            walls,
            ..AutoTakeoffInput::default()
        };
        let mut doc = ProjectDoc::default();
        doc.rows.clear();
        apply_auto_takeoff(&mut doc, &input).unwrap();
        // 理论量（3 位小数）：3.7×3×0.24-0.123=2.541；
        // 2.3×3×0.24-0.045=1.611；5.1×3×0.24-0.4536-0.07=3.148
        let expected: [(&str, f64); 3] = [("W001a", 2.541), ("W001b", 1.611), ("W002", 3.148)];
        // app 编辑/确认打戳后，审计表带规则版本/参数快照/时间
        if let Some(seg) = doc
            .rows
            .iter_mut()
            .find(|r| r.name.starts_with("W001a"))
            .and_then(|r| r.seg.as_mut())
        {
            seg.updated_at = "2026-12-29 21:00".into();
            seg.verified_at = "2026-12-29 21:05".into();
        }
        let evals = evaluate_tree(&doc);
        let audit = audit_rows(&doc);
        let bill = bill_of_quantities_rows(&doc);
        for (id, qty) in expected {
            let (row, ev) = doc
                .rows
                .iter()
                .zip(&evals)
                .find(|(r, _)| r.name.starts_with(id))
                .unwrap();
            assert_eq!(row.unit, "m³");
            assert!(
                (ev.subtotal.clone().unwrap() - qty).abs() < 1e-9,
                "{id} core 求值 {} != {qty}",
                ev.subtotal.clone().unwrap()
            );
            let audit_row = audit.iter().find(|a| a.name.starts_with(id)).unwrap();
            assert_eq!(audit_row.quantity, Some(qty), "{id} 审计表量");
            assert_eq!(audit_row.rule_version, "v1", "{id} 审计规则版本");
            assert_eq!(audit_row.param_snapshot, "层高=3m", "{id} 审计参数快照");
            if id == "W001a" {
                assert_eq!(audit_row.updated_at, "2026-12-29 21:00");
                assert_eq!(audit_row.verified_at, "2026-12-29 21:05");
            }
            let bill_row = bill
                .iter()
                .find(|b| b.item_name.starts_with(id))
                .unwrap_or_else(|| panic!("清单缺 {id}：{bill:?}"));
            assert_eq!(bill_row.unit, "m³");
            assert!(
                (bill_row.quantity - qty).abs() < 1e-9,
                "{id} 清单量 {} != {qty}",
                bill_row.quantity
            );
        }
        // Excel：计算书 sheet1 公式缓存值、清单 sheet3 数值、
        // 审计 sheet5 数值均含各段量
        let xlsx = std::env::temp_dir().join("gcsp_export_segment_consistency_test.xlsx");
        export_to_xlsx(&doc, &xlsx).expect("export xlsx");
        let sheet_numbers = |entry: &str| -> Vec<f64> {
            let xml = xlsx_entry_text(&xlsx, entry);
            xml.split("<v>")
                .skip(1)
                .filter_map(|part| part.split("</v>").next())
                .filter_map(|v| v.trim().parse::<f64>().ok())
                .collect()
        };
        for entry in [
            "xl/worksheets/sheet1.xml",
            "xl/worksheets/sheet3.xml",
            "xl/worksheets/sheet5.xml",
        ] {
            let nums = sheet_numbers(entry);
            for (id, qty) in expected {
                assert!(
                    nums.iter().any(|v| (v - qty).abs() < 1e-9),
                    "{entry} 缺 {id} 量 {qty}：{nums:?}"
                );
            }
        }
        // 审计表新四列（规则版本/参数快照/更新/核对时间）实际写出
        let strings = xlsx_entry_text(&xlsx, "xl/sharedStrings.xml");
        for expected in [
            "规则版本",
            "参数快照",
            "更新时间",
            "核对时间",
            "v1",
            "层高=3m",
            "2026-12-29 21:00",
            "2026-12-29 21:05",
        ] {
            assert!(
                strings.contains(expected),
                "审计表 sharedStrings 缺 {expected}"
            );
        }
        // PDF：清单工程量与明细结果文本（UTF-16BE hex）含各段量
        let pdf = std::env::temp_dir().join("gcsp_export_segment_consistency_test.pdf");
        export_to_pdf(&doc, &pdf).expect("export pdf");
        let bytes = std::fs::read(&pdf).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        let hex = |t: &str| -> String {
            t.chars()
                .map(|c| format!("{:04X}", c as u32))
                .collect::<String>()
        };
        for (id, qty) in expected {
            assert!(
                text.contains(&hex(&format!("{qty:.3}"))),
                "PDF 缺 {id} 清单量 {qty:.3}"
            );
            assert!(
                text.contains(&hex(&format!("{qty:.3} m³"))),
                "PDF 缺 {id} 明细结果 {qty:.3} m³"
            );
        }
    }

    #[test]
    fn exclude_from_total_export_bill_audit_xlsx_pdf_and_restore() {
        // beta.7 对账：同名同单位两行，一行勾不计入总量——
        // 清单/分类汇总只含计入行，明细/审计/PDF 行量保留并标记，
        // 取消后清单恢复含该行
        let mut counted = CalcRow::item(1, Specialty::Civil, "", "砌体墙", "6", "1", "m³", "");
        counted.location = "一层".into();
        counted.item_code = "010401001001".into();
        counted.item_feature = "240厚".into();
        let mut excluded = CalcRow::item(1, Specialty::Civil, "", "砌体墙", "10", "1", "m³", "");
        excluded.location = "A区".into();
        excluded.item_code = "010401001001".into();
        excluded.item_feature = "240厚".into();
        excluded.exclude_from_total = true;
        let mut doc = ProjectDoc {
            project_name: "不计对账".into(),
            rows: vec![
                CalcRow::group(0, Specialty::Civil, "砌体工程"),
                counted,
                excluded,
            ],
            ..Default::default()
        };

        // 清单聚合：同清单项只计 6，不计行不并入
        let bill = bill_of_quantities_rows(&doc);
        assert_eq!(bill.len(), 1, "{bill:?}");
        assert!((bill[0].quantity - 6.0).abs() < 1e-9, "清单只含计入行");
        assert_eq!(bill[0].row_count, 1);

        // 审计表：两行都在，部位/不计标志/行量齐全
        let audit = audit_rows(&doc);
        assert_eq!(audit.len(), 2);
        assert_eq!(audit[0].location, "一层");
        assert!(!audit[0].exclude_from_total);
        assert_eq!(audit[1].location, "A区");
        assert!(audit[1].exclude_from_total);
        assert_eq!(audit[1].quantity, Some(10.0), "不计行量保留列示");

        // xlsx：明细带部位列与不计标记，汇总/清单带不计明示行
        let path = std::env::temp_dir().join("gcsp_export_exclude_total_test.xlsx");
        export_to_xlsx(&doc, &path).expect("export exclude");
        let strings = xlsx_entry_text(&path, "xl/sharedStrings.xml");
        for expected in [
            "部位",
            "A区",
            "不计入总量",
            "含不计入总量行 1 行",
            "否·不计入总量",
        ] {
            assert!(strings.contains(expected), "sharedStrings 缺 {expected}");
        }

        // PDF：明细含部位与不计标记（UTF-16BE hex 写入内容流）
        let pdf_path = std::env::temp_dir().join("gcsp_export_exclude_total_test.pdf");
        export_to_pdf(&doc, &pdf_path).expect("export pdf exclude");
        let pdf_text = String::from_utf8_lossy(&std::fs::read(&pdf_path).unwrap()).into_owned();
        let hex = |t: &str| {
            t.chars()
                .map(|c| format!("{:04X}", c as u32))
                .collect::<String>()
        };
        assert!(pdf_text.contains(&hex("部位")), "PDF 缺部位列头");
        assert!(pdf_text.contains(&hex("A区")), "PDF 缺部位值");
        assert!(pdf_text.contains(&hex("（不计入总量）")), "PDF 缺不计标记");
        assert!(pdf_text.contains(&hex("10.000 m³")), "PDF 不计行量保留显示");

        // 取消不计 → 清单恢复 6+10
        doc.rows[2].exclude_from_total = false;
        let bill = bill_of_quantities_rows(&doc);
        assert_eq!(bill.len(), 1);
        assert!((bill[0].quantity - 16.0).abs() < 1e-9, "取消后清单恢复");
        assert_eq!(bill[0].row_count, 2);
    }

    #[test]
    fn scoped_export_current_sheet_vs_all_sheets_totals() {
        // beta.8：两张计算表各一行同清单项 + 默认表一行不计入总量行。
        // 当前表导出总量只含本表、全部总表含两表、不计行不进任一总量；
        // 计算书按表分 sheet 页，标题明示口径，审计表带计算表列。
        use gcsp_core::CalcSheet;
        let mut group1 = CalcRow::group(0, Specialty::Civil, "砌体工程");
        group1.sheet_id = "sheet-1".into();
        let mut counted1 = CalcRow::item(1, Specialty::Civil, "", "砌体墙", "6", "1", "m³", "");
        counted1.item_code = "010401001001".into();
        counted1.item_feature = "240厚".into();
        counted1.sheet_id = "sheet-1".into();
        let mut excluded1 = CalcRow::item(1, Specialty::Civil, "", "砌体墙", "100", "1", "m³", "");
        excluded1.item_code = "010401001001".into();
        excluded1.item_feature = "240厚".into();
        excluded1.exclude_from_total = true;
        excluded1.sheet_id = "sheet-1".into();
        let mut group2 = CalcRow::group(0, Specialty::Decoration, "装修工程");
        group2.sheet_id = "sheet-2".into();
        let mut counted2 = CalcRow::item(1, Specialty::Civil, "", "砌体墙", "10", "1", "m³", "");
        counted2.item_code = "010401001001".into();
        counted2.item_feature = "240厚".into();
        counted2.sheet_id = "sheet-2".into();
        let doc = ProjectDoc {
            project_name: "多表工程".into(),
            rows: vec![group1, counted1, excluded1, group2, counted2],
            sheets: vec![
                CalcSheet {
                    id: "sheet-1".into(),
                    name: "土建表".into(),
                    folder_id: String::new(),
                },
                CalcSheet {
                    id: "sheet-2".into(),
                    name: "装修表".into(),
                    folder_id: String::new(),
                },
            ],
            active_sheet_id: "sheet-2".into(),
            ..Default::default()
        };

        // 清单总量：当前表只含本表，全部含两表，不计 100 不进总量
        let bill1 = bill_of_quantities_rows_scoped(&doc, Some("sheet-1"));
        assert_eq!(bill1.len(), 1, "{bill1:?}");
        assert!((bill1[0].quantity - 6.0).abs() < 1e-9, "土建表只计 6");
        assert_eq!(bill1[0].row_count, 1);
        let bill2 = bill_of_quantities_rows_scoped(&doc, Some("sheet-2"));
        assert_eq!(bill2.len(), 1, "{bill2:?}");
        assert!((bill2[0].quantity - 10.0).abs() < 1e-9, "装修表只计 10");
        let bill_all = bill_of_quantities_rows_scoped(&doc, None);
        assert_eq!(bill_all.len(), 1, "{bill_all:?}");
        assert!((bill_all[0].quantity - 16.0).abs() < 1e-9, "全部 6+10");
        assert_eq!(bill_all[0].row_count, 2);
        assert_eq!(bill_of_quantities_rows(&doc), bill_all, "旧入口=全部");

        // 审计表：范围过滤 + 计算表名
        let audit2 = audit_rows_scoped(&doc, Some("sheet-2"));
        assert_eq!(audit2.len(), 1);
        assert_eq!(audit2[0].sheet_id, "sheet-2");
        assert_eq!(audit2[0].sheet_name, "装修表");
        let audit_all = audit_rows(&doc);
        assert_eq!(audit_all.len(), 3, "含不计行");
        assert_eq!(audit_all[0].sheet_name, "土建表");
        assert!(audit_all[1].exclude_from_total);

        // 未归属行（sheet_id 空）按 core 口径归当前表（装修表）
        let mut doc_empty = doc.clone();
        doc_empty.rows.push(CalcRow::item(
            1,
            Specialty::Civil,
            "",
            "未归属行",
            "1",
            "1",
            "m³",
            "",
        ));
        assert!(
            audit_rows_scoped(&doc_empty, Some("sheet-2"))
                .iter()
                .any(|a| a.name == "未归属行" && a.sheet_name == "装修表"),
            "空 sheet_id 行应归当前表"
        );

        // 口径文案
        assert_eq!(export_scope_label(&doc, None), "全部工程总表（所有计算表）");
        assert_eq!(
            export_scope_label(&doc, Some("sheet-2")),
            "当前计算表：装修表"
        );

        let sheet_numbers = |path: &Path, entry: &str| -> Vec<f64> {
            xlsx_entry_text(path, entry)
                .split("<v>")
                .skip(1)
                .filter_map(|part| part.split("</v>").next())
                .filter_map(|v| v.trim().parse::<f64>().ok())
                .collect()
        };

        // 当前表 xlsx：只有装修表计算书页；清单页（sheet2）总量 10
        let cur = std::env::temp_dir().join("gcsp_export_scoped_current_test.xlsx");
        export_workbook_scoped(&doc, &cur, Some("sheet-2")).expect("export current sheet");
        let workbook_xml = xlsx_entry_text(&cur, "xl/workbook.xml");
        assert!(workbook_xml.contains("装修表"), "{workbook_xml}");
        assert!(!workbook_xml.contains("土建表"), "当前表不得出他表页");
        let strings = xlsx_entry_text(&cur, "xl/sharedStrings.xml");
        assert!(strings.contains("当前计算表：装修表"), "标题口径明示");
        assert!(strings.contains("计算表"), "审计表计算表列");
        let bill_nums = sheet_numbers(&cur, "xl/worksheets/sheet2.xml");
        assert!(
            bill_nums.iter().any(|v| (v - 10.0).abs() < 1e-9),
            "当前表清单总量 10：{bill_nums:?}"
        );
        assert!(
            !bill_nums.iter().any(|v| (v - 16.0).abs() < 1e-9),
            "当前表清单不得含全部总量 16"
        );

        // 全部 xlsx：两张计算书页（土建表/装修表）+ 清单页（sheet3）总量 16
        let all = std::env::temp_dir().join("gcsp_export_scoped_all_test.xlsx");
        export_workbook_scoped(&doc, &all, None).expect("export all sheets");
        let workbook_xml = xlsx_entry_text(&all, "xl/workbook.xml");
        for page in ["土建表", "装修表"] {
            assert!(workbook_xml.contains(page), "缺计算书页 {page}");
        }
        assert_eq!(
            workbook_xml.matches("<sheet ").count(),
            7,
            "2 计算书+5 固定页"
        );
        let strings = xlsx_entry_text(&all, "xl/sharedStrings.xml");
        assert!(
            strings.contains("全部工程总表（所有计算表）"),
            "标题口径明示"
        );
        let bill_nums = sheet_numbers(&all, "xl/worksheets/sheet3.xml");
        assert!(
            bill_nums.iter().any(|v| (v - 16.0).abs() < 1e-9),
            "全部清单总量 16：{bill_nums:?}"
        );
        assert!(
            !bill_nums.iter().any(|v| *v >= 100.0),
            "不计行 100 不得进清单总量：{bill_nums:?}"
        );

        // PDF 同口径：当前表标题+总量 10、无 16；全部标题+16
        let hex = |t: &str| {
            t.chars()
                .map(|c| format!("{:04X}", c as u32))
                .collect::<String>()
        };
        let pdf_cur = std::env::temp_dir().join("gcsp_export_scoped_current_test.pdf");
        export_to_pdf_scoped(&doc, &pdf_cur, Some("sheet-2")).expect("pdf current");
        let text = String::from_utf8_lossy(&std::fs::read(&pdf_cur).unwrap()).into_owned();
        assert!(text.contains(&hex("当前计算表：装修表")), "PDF 当前表口径");
        assert!(text.contains(&hex("10.000")), "PDF 当前表总量");
        assert!(!text.contains(&hex("16.000")), "PDF 当前表不得含全部总量");
        let pdf_all = std::env::temp_dir().join("gcsp_export_scoped_all_test.pdf");
        export_to_pdf_scoped(&doc, &pdf_all, None).expect("pdf all");
        let text = String::from_utf8_lossy(&std::fs::read(&pdf_all).unwrap()).into_owned();
        assert!(
            text.contains(&hex("全部工程总表（所有计算表）")),
            "PDF 全部口径"
        );
        assert!(text.contains(&hex("16.000")), "PDF 全部总量");
    }

    #[test]
    fn excel_sheet_name_sanitize_truncate_dedupe() {
        let mut used: HashSet<String> = [BILL_SHEET_NAME.to_lowercase()].into_iter().collect();
        // 非法字符换 _、与固定页名重名追加序号
        assert_eq!(excel_sheet_name("工程量清单", &mut used), "工程量清单 (2)");
        assert_eq!(
            excel_sheet_name("一层/二层:墙*?", &mut used),
            "一层_二层_墙__"
        );
        // 重名（大小写不敏感）去重
        assert_eq!(excel_sheet_name("SheetA", &mut used), "SheetA");
        assert_eq!(excel_sheet_name("sheeta", &mut used), "sheeta (2)");
        // 超 31 字符截断，去重后缀仍不超限
        let long = "表".repeat(40);
        let name = excel_sheet_name(&long, &mut used);
        assert_eq!(name.chars().count(), 31);
        let name2 = excel_sheet_name(&long, &mut used);
        assert!(
            name2.chars().count() <= 31 && name2.ends_with(" (2)"),
            "{name2}"
        );
        // 空名回退
        assert_eq!(excel_sheet_name("  ", &mut used), "计算表");
    }

    /// 读回 xlsx（zip）中某个条目的文本内容。
    fn xlsx_entry_text(path: &Path, entry: &str) -> String {
        use std::io::Read;
        let file = std::fs::File::open(path).expect("xlsx exists");
        let mut zip = zip::ZipArchive::new(file).expect("xlsx is a zip");
        let mut text = String::new();
        zip.by_name(entry)
            .unwrap_or_else(|_| panic!("missing zip entry {entry}"))
            .read_to_string(&mut text)
            .expect("entry is utf8 xml");
        text
    }

    #[test]
    fn export_diff_report_xlsx_summary_and_detail_sheets() {
        use gcsp_core::{AffectedRow, DiffKind};
        let manual_row = AffectedRow {
            row_index: 1,
            var_name: "M2".into(),
            name: "手改行".into(),
            manual_override: true,
            locked: false,
            review_status: ReviewStatus::ManualOverride,
            requires_manual_confirm: true,
        };
        let diffs = vec![
            MeasurementDiff {
                measurement_id: "D01_M001".into(),
                drawing_id: "D01".into(),
                label: "D01 客厅地面面积".into(),
                kind: DiffKind::Changed,
                old_value: Some(20.0),
                new_value: Some(22.0),
                delta: Some(2.0),
                delta_percent: Some(10.0),
                old_unit: Some("m²".into()),
                new_unit: Some("m²".into()),
                unit_changed: false,
                affected_rows: Vec::new(),
            },
            MeasurementDiff {
                measurement_id: "D01_M002".into(),
                drawing_id: "D01".into(),
                label: "D01 卧室地面面积".into(),
                kind: DiffKind::Changed,
                old_value: Some(10.0),
                new_value: Some(11.0),
                delta: Some(1.0),
                delta_percent: Some(10.0),
                old_unit: Some("m²".into()),
                new_unit: Some("m²".into()),
                unit_changed: false,
                affected_rows: vec![manual_row],
            },
            MeasurementDiff {
                measurement_id: "D02_M001".into(),
                drawing_id: "D02".into(),
                label: "D02 新增墙长".into(),
                kind: DiffKind::Added,
                old_value: None,
                new_value: Some(5.0),
                delta: None,
                delta_percent: None,
                old_unit: None,
                new_unit: Some("m".into()),
                unit_changed: false,
                affected_rows: Vec::new(),
            },
        ];
        let path = std::env::temp_dir().join("gcsp_export_diff_report_test.xlsx");
        export_diff_report_xlsx(&diffs, &path).expect("export diff report");
        assert!(std::fs::metadata(&path).unwrap().len() > 1000);

        // 读回 zip：workbook.xml 含概要+明细两个 sheet 名，且只有两个 sheet
        let workbook_xml = xlsx_entry_text(&path, "xl/workbook.xml");
        assert!(
            workbook_xml.contains(DIFF_REPORT_SUMMARY_SHEET_NAME),
            "{workbook_xml}"
        );
        assert!(
            workbook_xml.contains(DIFF_REPORT_DETAIL_SHEET_NAME),
            "{workbook_xml}"
        );
        assert_eq!(workbook_xml.matches("<sheet ").count(), 2, "{workbook_xml}");
        // 共享字符串含概要指标、明细标签与待确认标记
        let strings = xlsx_entry_text(&path, "xl/sharedStrings.xml");
        for expected in [
            "差异总数",
            "待人工确认",
            "按图纸分组",
            "变化幅度 Top",
            "D01 客厅地面面积",
            "⚠ 待确认",
            "手改行",
        ] {
            assert!(strings.contains(expected), "sharedStrings 缺 {expected}");
        }

        // 持久化记录入口：保留记录时间/状态/备注，待确认按 applied 判定
        let mut record = diffs[1].to_record("2026-12-25 10:30", false);
        record.note = "等设计确认".into();
        let path2 = std::env::temp_dir().join("gcsp_export_diff_records_report_test.xlsx");
        export_diff_records_report_xlsx(&[record], &path2).expect("export diff records report");
        let workbook_xml = xlsx_entry_text(&path2, "xl/workbook.xml");
        assert!(workbook_xml.contains(DIFF_REPORT_SUMMARY_SHEET_NAME));
        assert!(workbook_xml.contains(DIFF_REPORT_DETAIL_SHEET_NAME));
        let strings = xlsx_entry_text(&path2, "xl/sharedStrings.xml");
        for expected in ["2026-12-25 10:30", "待人工确认", "等设计确认"] {
            assert!(strings.contains(expected), "sharedStrings 缺 {expected}");
        }

        // 空差异：仍生成概要+明细两 sheet（占位行），不报错
        let path3 = std::env::temp_dir().join("gcsp_export_diff_report_empty_test.xlsx");
        export_diff_report_xlsx(&[], &path3).expect("export empty diff report");
        let workbook_xml = xlsx_entry_text(&path3, "xl/workbook.xml");
        assert_eq!(workbook_xml.matches("<sheet ").count(), 2);
        assert!(xlsx_entry_text(&path3, "xl/sharedStrings.xml").contains("（无差异）"));
    }
}
