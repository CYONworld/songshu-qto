use gcsp_core::formula::{parse_formula, to_excel_formula};
use gcsp_core::{
    builtin_constants, evaluate_tree, parameter_vars, summarize_by_list_item, ProjectDoc,
    ReviewStatus, RowKind,
};

/// 计算书 sheet 名（与清单 sheet 并存）。
pub const DETAIL_SHEET_NAME: &str = "树状工程量计算书";
/// 清单格式 sheet 名：序号/项目编码/项目名称/项目特征/单位/工程量。
pub const BILL_SHEET_NAME: &str = "工程量清单";
/// 分类汇总 sheet 名。
pub const SUMMARY_SHEET_NAME: &str = "工程量分类汇总表";
/// 工程参数表 sheet 名（层高/墙厚/保温系数…，公式引用来源可审计）。
pub const PARAMETER_SHEET_NAME: &str = "工程参数表";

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
pub fn bill_of_quantities_rows(doc: &ProjectDoc) -> Vec<BillOfQuantitiesRow> {
    summarize_by_list_item(doc)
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
use rust_xlsxwriter::*;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub fn export_to_xlsx(doc: &ProjectDoc, path: &Path) -> Result<(), String> {
    let evals = evaluate_tree(doc);
    let mut workbook = Workbook::new();

    let title_fmt = Format::new().set_bold().set_font_size(14).set_align(FormatAlign::Center);
    let header_fmt = Format::new()
        .set_bold().set_background_color(Color::RGB(0xEFF3F8)).set_font_color(Color::RGB(0x1E293B))
        .set_border(FormatBorder::Thin).set_align(FormatAlign::Center).set_align(FormatAlign::VerticalCenter);
    let grp0_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xE8EEF5)).set_border(FormatBorder::Thin);
    let grp1_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xF1F5FA)).set_border(FormatBorder::Thin);
    let grp2_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xF7F9FC)).set_border(FormatBorder::Thin);
    let left_fmt = Format::new().set_border(FormatBorder::Thin).set_align(FormatAlign::Left);
    let center_fmt = Format::new().set_border(FormatBorder::Thin).set_align(FormatAlign::Center);
    let qty_fmt = Format::new().set_bold().set_font_color(Color::RGB(0x1D4ED8)).set_border(FormatBorder::Thin).set_num_format("0.000").set_align(FormatAlign::Right);
    let warn_fmt = Format::new().set_bold().set_font_color(Color::RGB(0xB45309)).set_background_color(Color::RGB(0xFEF3C7)).set_border(FormatBorder::Thin).set_align(FormatAlign::Center);
    let source_fmt = Format::new().set_font_color(Color::RGB(0x1E40AF)).set_border(FormatBorder::Thin).set_align(FormatAlign::Left).set_text_wrap();
    // 核对状态列配色：已核对绿 / 待核对灰 / 手动覆盖黄 / 错误红 / 仅公式可推导蓝
    let status_verified_fmt = Format::new().set_font_color(Color::RGB(0x15803D)).set_background_color(Color::RGB(0xDCFCE7)).set_border(FormatBorder::Thin).set_align(FormatAlign::Center);
    let status_pending_fmt = Format::new().set_font_color(Color::RGB(0x475569)).set_border(FormatBorder::Thin).set_align(FormatAlign::Center);
    let status_error_fmt = Format::new().set_bold().set_font_color(Color::RGB(0xB91C1C)).set_background_color(Color::RGB(0xFEE2E2)).set_border(FormatBorder::Thin).set_align(FormatAlign::Center);
    let status_formula_fmt = Format::new().set_font_color(Color::RGB(0x1D4ED8)).set_background_color(Color::RGB(0xDBEAFE)).set_border(FormatBorder::Thin).set_align(FormatAlign::Center);

    let mut ws_detail = Worksheet::new();
    ws_detail.set_name(DETAIL_SHEET_NAME).map_err(|e| e.to_string())?;
    let mut ws_summary = Worksheet::new();
    ws_summary.set_name(SUMMARY_SHEET_NAME).map_err(|e| e.to_string())?;
    let mut ws_bill = Worksheet::new();
    ws_bill.set_name(BILL_SHEET_NAME).map_err(|e| e.to_string())?;
    let mut ws_params = Worksheet::new();
    ws_params.set_name(PARAMETER_SHEET_NAME).map_err(|e| e.to_string())?;

    ws_detail.merge_range(0, 0, 0, 9, &format!("{} - 工程量计算书", doc.project_name), &title_fmt).map_err(|e| e.to_string())?;
    ws_detail.set_row_height(0, 28).map_err(|e| e.to_string())?;

    let headers = ["编号", "项目名称", "计算公式（含注释）", "单位", "工程量(公式)", "引用代码", "备注", "来源追溯", "人工覆盖", "核对状态"];
    let widths = [11.0, 28.0, 48.0, 8.0, 16.0, 12.0, 28.0, 32.0, 13.0, 16.0];
    for (col, (h, w)) in headers.iter().zip(widths.iter()).enumerate() {
        ws_detail.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }
    ws_detail.set_row_height(1, 24).map_err(|e| e.to_string())?;
    ws_detail.set_freeze_panes(2, 0).map_err(|e| e.to_string())?;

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
    let mut summary_items: BTreeMap<(String, String, String), f64> = BTreeMap::new();

    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        let indent = "  ".repeat(row.level as usize);
        if row.kind == RowKind::Group {
            let gfmt = match row.level { 0 => &grp0_fmt, 1 => &grp1_fmt, _ => &grp2_fmt };
            let xj_text = if let Some((v, _)) = ev.single_unit_sum {
                format!("XJ[{v:.3}][小计]")
            } else if !ev.group_totals.is_empty() {
                let parts: Vec<String> = ev.group_totals.iter().map(|(u, v)| format!("{v:.3}{u}")).collect();
                format!("小计: {}", parts.join(" | "))
            } else { "XJ[0][小计]".into() };
            ws_detail.write_with_format(excel_row, 0, ev.tree_code.as_str(), gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 1, &format!("{indent}{}", row.name), gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 2, &xj_text, gfmt).map_err(|e| e.to_string())?;
            if let Some((v, ref u)) = ev.single_unit_sum {
                ws_detail.write_with_format(excel_row, 3, u.as_str(), gfmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 4, v, gfmt).map_err(|e| e.to_string())?;
            } else {
                ws_detail.write_with_format(excel_row, 3, "", gfmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 4, "", gfmt).map_err(|e| e.to_string())?;
            }
            ws_detail.write_with_format(excel_row, 5, "", gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 6, row.note.as_str(), gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 7, "", gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 8, "", gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 9, "", gfmt).map_err(|e| e.to_string())?;
            ws_detail.set_row_height(excel_row, 22).map_err(|e| e.to_string())?;
            excel_row += 1;
            continue;
        }

        let r1 = excel_row + 1;
        let e_cell = format!("E{r1}");
        ws_detail.write_with_format(excel_row, 0, ev.tree_code.as_str(), &left_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 1, &format!("{indent}{}", row.name), &left_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 2, row.formula.as_str(), &left_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 3, row.unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;

        let mult_suffix = match ev.count_value {
            Ok(cv) if (cv - 1.0).abs() > 1e-9 => format!("*({cv})"),
            _ => String::new(),
        };
        let formula_str = match parse_formula(&row.formula) {
            Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map)
                .map(|s| format!("=ROUND(({s}){mult_suffix},{})", doc.total_decimals))
                .unwrap_or_else(|_| ev.subtotal.as_ref().map(|v| format!("{v}")).unwrap_or_else(|_| "0".into())),
            _ => "0".into(),
        };
        let mut f_qty = Formula::new(&formula_str);
        if let Ok(v) = ev.subtotal {
            f_qty = f_qty.set_result(format!("{v}"));
            *summary_items.entry((row.specialty.label().to_string(), row.name.clone(), row.unit.clone())).or_insert(0.0) += v;
        }
        ws_detail.write_with_format(excel_row, 4, f_qty, &qty_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 5, row.var_name.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 6, row.note.as_str(), &left_fmt).map_err(|e| e.to_string())?;
        // v1.2.0: 来源追溯列（优先可读标签，其次量测 ID 对应标签）+ 人工覆盖列
        let source_text = row.source_label.clone()
            .or_else(|| row.source_measurement_id.as_ref().and_then(|mid| {
                doc.measurements.iter().find(|m| &m.id == mid).map(|m| format!("{} ({mid})", m.label))
            }))
            .or_else(|| row.source_measurement_id.clone())
            .unwrap_or_default();
        ws_detail.write_with_format(excel_row, 7, source_text.as_str(), &source_fmt).map_err(|e| e.to_string())?;
        if row.manual_override {
            ws_detail.write_with_format(excel_row, 8, "⚠ 人工覆盖", &warn_fmt).map_err(|e| e.to_string())?;
        } else {
            ws_detail.write_with_format(excel_row, 8, "", &center_fmt).map_err(|e| e.to_string())?;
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
        ws_detail.write_with_format(excel_row, 9, status_text.as_str(), status_fmt).map_err(|e| e.to_string())?;

        var_cell_map.insert(ev.seq_label.clone(), e_cell.clone());
        let vn = row.var_name.trim();
        if !vn.is_empty() { var_cell_map.insert(vn.to_string(), e_cell); }
        excel_row += 1;
    }

    ws_summary.merge_range(0, 0, 0, 4, &format!("{} - 工程量分类汇总表", doc.project_name), &title_fmt).map_err(|e| e.to_string())?;
    for (col, (h, w)) in ["序号", "专业", "项目名称", "合计工程量", "单位"].iter().zip([8.0, 12.0, 32.0, 18.0, 10.0].iter()).enumerate() {
        ws_summary.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }
    let mut s_row: u32 = 2;
    for (idx, ((spec, name, unit), pre_sum)) in summary_items.iter().enumerate() {
        ws_summary.write_with_format(s_row, 0, (idx + 1) as i64, &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 1, spec.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 2, name.as_str(), &left_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 3, *pre_sum, &qty_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 4, unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        s_row += 1;
    }

    // ---- beta.5 清单格式 sheet（与计算书并存）：序号/项目编码/名称/特征/单位/工程量 ----
    ws_bill.merge_range(0, 0, 0, 5, &format!("{} - 工程量清单", doc.project_name), &title_fmt).map_err(|e| e.to_string())?;
    ws_bill.set_row_height(0, 28).map_err(|e| e.to_string())?;
    for (col, (h, w)) in ["序号", "项目编码", "项目名称", "项目特征", "单位", "工程量"]
        .iter().zip([8.0, 16.0, 30.0, 44.0, 10.0, 16.0].iter()).enumerate()
    {
        ws_bill.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_bill.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }
    ws_bill.set_row_height(1, 24).map_err(|e| e.to_string())?;
    ws_bill.set_freeze_panes(2, 0).map_err(|e| e.to_string())?;
    let mut b_row: u32 = 2;
    for bill in bill_of_quantities_rows(doc) {
        ws_bill.write_with_format(b_row, 0, bill.seq as i64, &center_fmt).map_err(|e| e.to_string())?;
        // 项目编码按文本写，保留前导零
        ws_bill.write_with_format(b_row, 1, bill.item_code.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_bill.write_with_format(b_row, 2, bill.item_name.as_str(), &left_fmt).map_err(|e| e.to_string())?;
        ws_bill.write_with_format(b_row, 3, bill.item_feature.as_str(), &source_fmt).map_err(|e| e.to_string())?;
        ws_bill.write_with_format(b_row, 4, bill.unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_bill.write_with_format(b_row, 5, bill.quantity, &qty_fmt).map_err(|e| e.to_string())?;
        b_row += 1;
    }

    // ---- beta.5 工程参数表 sheet：公式引用参数的来源可审计 ----
    ws_params.merge_range(0, 0, 0, 4, &format!("{} - 工程参数表", doc.project_name), &title_fmt).map_err(|e| e.to_string())?;
    ws_params.set_row_height(0, 28).map_err(|e| e.to_string())?;
    for (col, (h, w)) in ["参数名（公式变量）", "值", "单位", "分组", "说明"]
        .iter().zip([22.0, 14.0, 10.0, 14.0, 52.0].iter()).enumerate()
    {
        ws_params.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_params.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }
    ws_params.set_freeze_panes(2, 0).map_err(|e| e.to_string())?;
    let mut p_row: u32 = 2;
    if doc.parameters.is_empty() {
        ws_params.write_with_format(p_row, 0, "（未设置工程参数，公式中的层高/墙厚等需在参数表维护）", &left_fmt).map_err(|e| e.to_string())?;
    }
    for param in &doc.parameters {
        ws_params.write_with_format(p_row, 0, param.name.as_str(), &left_fmt).map_err(|e| e.to_string())?;
        ws_params.write_with_format(p_row, 1, param.value, &qty_fmt).map_err(|e| e.to_string())?;
        ws_params.write_with_format(p_row, 2, param.unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_params.write_with_format(p_row, 3, param.group.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_params.write_with_format(p_row, 4, param.note.as_str(), &source_fmt).map_err(|e| e.to_string())?;
        p_row += 1;
    }

    workbook.push_worksheet(ws_detail);
    workbook.push_worksheet(ws_bill);
    workbook.push_worksheet(ws_summary);
    workbook.push_worksheet(ws_params);
    workbook.save(path).map_err(|e| format!("保存 Excel 失败: {e}"))?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use gcsp_core::{CalcRow, MeasureKind, MeasurementRecord, Specialty};

    #[test]
    fn export_with_source_and_measurement_var() {
        let meas = MeasurementRecord {
            id: "D01_M001".into(), drawing_id: "D01".into(), layer: "ROOM".into(),
            kind: MeasureKind::Area, raw_value: 22.68, unit: "m²".into(),
            label: "D01 / ROOM / 闭合#1 / 面积".into(),
        };
        let mut row = CalcRow::item_from_measurement(1, Specialty::Decoration, "房间地面", "D01_M001[面积]", "m²", "图纸关联", &meas);
        row.manual_override = true;
        row.locked = true; // 核对状态列应显示 手动覆盖 🔒锁定
        let doc = ProjectDoc {
            schema_version: 2, project_name: "测试工程".into(), expr_decimals: 4, total_decimals: 3,
            rows: vec![CalcRow::group(0, Specialty::Decoration, "装修"), row],
            drawings: Vec::new(), measurements: vec![meas], mappings: Vec::new(), custom_templates: Vec::new(),
            parameters: gcsp_core::default_parameters(),
        };
        let path = std::env::temp_dir().join("gcsp_export_test_v120.xlsx");
        export_to_xlsx(&doc, &path).expect("export should succeed");
        let bytes = std::fs::read(&path).expect("xlsx exists");
        assert!(bytes.len() > 1000);
    }

    #[test]
    fn bill_rows_aggregate_and_export_with_params() {
        let mut wall1 = CalcRow::item(2, Specialty::Civil, "", "砌体墙", "42*层高*墙厚", "1", "m³", "备注特征");
        wall1.item_code = "010401001001".into();
        wall1.item_feature = "240厚页岩砖".into();
        wall1.floor = "一层".into();
        let mut wall2 = CalcRow::item(2, Specialty::Civil, "", "砌体墙", "10*层高*墙厚", "1", "m³", "");
        wall2.item_code = "010401001001".into();
        wall2.item_feature = "240厚页岩砖".into();
        wall2.floor = "二层".into();
        let ground = CalcRow::item(2, Specialty::Decoration, "", "客厅地面", "22.68", "1", "m²", "地砖");
        let doc = ProjectDoc {
            rows: vec![CalcRow::group(0, Specialty::Civil, "土建"), wall1, wall2, ground],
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
        // xlsx 为 zip：sheet 文件名在本地文件头中明文出现，4 个 sheet 应齐全
        let text = String::from_utf8_lossy(&bytes);
        for sheet in ["sheet1.xml", "sheet2.xml", "sheet3.xml", "sheet4.xml"] {
            assert!(text.contains(sheet), "missing {sheet}");
        }
    }
}
