use gcsp_core::formula::{parse_formula, to_excel_formula};
use gcsp_core::{builtin_constants, evaluate_tree, ProjectDoc, RowKind};
use rust_xlsxwriter::*;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub fn export_to_xlsx(doc: &ProjectDoc, path: &Path) -> Result<(), String> {
    let evals = evaluate_tree(doc);
    let mut workbook = Workbook::new();

    let title_fmt = Format::new().set_bold().set_font_size(14).set_align(FormatAlign::Center);
    let header_fmt = Format::new()
        .set_bold().set_background_color(Color::RGB(0xE1EAF4)).set_font_color(Color::RGB(0x1E3A5F))
        .set_border(FormatBorder::Thin).set_align(FormatAlign::Center).set_align(FormatAlign::VerticalCenter);
    let grp0_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xDCE8F6)).set_border(FormatBorder::Thin);
    let grp1_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xEAF1F9)).set_border(FormatBorder::Thin);
    let grp2_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xF3F7FC)).set_border(FormatBorder::Thin);
    let text_fmt = Format::new().set_border(FormatBorder::Thin);
    let center_fmt = Format::new().set_border(FormatBorder::Thin).set_align(FormatAlign::Center);
    let num_fmt = Format::new().set_border(FormatBorder::Thin).set_num_format("0.000");
    let qty_fmt = Format::new().set_bold().set_font_color(Color::RGB(0x1D4ED8)).set_border(FormatBorder::Thin).set_num_format("0.000");

    let mut ws_detail = Worksheet::new();
    ws_detail.set_name("树状工程量计算书").map_err(|e| e.to_string())?;
    let mut ws_summary = Worksheet::new();
    ws_summary.set_name("工程量分类汇总表").map_err(|e| e.to_string())?;

    ws_detail.merge_range(0, 0, 0, 7, &format!("{} - 工程量计算书", doc.project_name), &title_fmt).map_err(|e| e.to_string())?;
    ws_detail.set_row_height(0, 28).map_err(|e| e.to_string())?;

    let headers = ["编号", "项目名称", "计算公式（含注释）", "单位", "计算结果", "倍数", "工程量", "引用代码"];
    let widths = [11.0, 28.0, 44.0, 8.0, 14.0, 10.0, 15.0, 12.0];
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

    let mut excel_row: u32 = 2;
    let mut summary_items: BTreeMap<(String, String, String), f64> = BTreeMap::new();

    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        let indent = "  ".repeat(row.level as usize);
        if row.kind == RowKind::Group {
            let gfmt = match row.level { 0 => &grp0_fmt, 1 => &grp1_fmt, _ => &grp2_fmt };
            let xj_text = if let Some((v, ref _u)) = ev.single_unit_sum {
                format!("XJ[{v:.3}][小计]")
            } else if !ev.group_totals.is_empty() {
                let parts: Vec<String> = ev.group_totals.iter().map(|(u, v)| format!("{v:.3}{u}")).collect();
                format!("小计: {}", parts.join(" | "))
            } else {
                "XJ[0][小计]".into()
            };
            ws_detail.write_with_format(excel_row, 0, ev.tree_code.as_str(), gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 1, &format!("{indent}{}", row.name), gfmt).map_err(|e| e.to_string())?;
            ws_detail.write_with_format(excel_row, 2, &xj_text, gfmt).map_err(|e| e.to_string())?;
            if let Some((v, ref u)) = ev.single_unit_sum {
                ws_detail.write_with_format(excel_row, 3, u.as_str(), gfmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 4, "", gfmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 5, "", gfmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 6, v, gfmt).map_err(|e| e.to_string())?;
            } else {
                for c in 3..7 { ws_detail.write_with_format(excel_row, c, "", gfmt).map_err(|e| e.to_string())?; }
            }
            ws_detail.write_with_format(excel_row, 7, "", gfmt).map_err(|e| e.to_string())?;
            ws_detail.set_row_height(excel_row, 22).map_err(|e| e.to_string())?;
            excel_row += 1;
            continue;
        }

        let r1 = excel_row + 1;
        let (e_cell, f_cell, g_cell) = (format!("E{r1}"), format!("F{r1}"), format!("G{r1}"));

        ws_detail.write_with_format(excel_row, 0, ev.tree_code.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 1, &format!("{indent}{}", row.name), &text_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 2, row.formula.as_str(), &text_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 3, row.unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;

        let e_formula_str = match parse_formula(&row.formula) {
            Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map).map(|s| format!("={s}"))
                .unwrap_or_else(|_| ev.expr_value.as_ref().map(|v| format!("{v}")).unwrap_or_else(|_| "0".into())),
            _ => "0".into(),
        };
        let mut e_formula = Formula::new(&e_formula_str);
        if let Ok(v) = ev.expr_value { e_formula = e_formula.set_result(format!("{v}")); }
        ws_detail.write_with_format(excel_row, 4, e_formula, &num_fmt).map_err(|e| e.to_string())?;

        let f_formula_str = match parse_formula(&row.count_expr) {
            Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map).map(|s| format!("={s}"))
                .unwrap_or_else(|_| ev.count_value.as_ref().map(|v| format!("{v}")).unwrap_or_else(|_| "1".into())),
            _ => "1".into(),
        };
        let mut f_formula = Formula::new(&f_formula_str);
        if let Ok(v) = ev.count_value { f_formula = f_formula.set_result(format!("{v}")); }
        ws_detail.write_with_format(excel_row, 5, f_formula, &num_fmt).map_err(|e| e.to_string())?;

        let mut g_formula = Formula::new(&format!("=ROUND({e_cell}*{f_cell},{})", doc.total_decimals));
        if let Ok(v) = ev.subtotal {
            g_formula = g_formula.set_result(format!("{v}"));
            *summary_items.entry((row.specialty.label().to_string(), row.name.clone(), row.unit.clone())).or_insert(0.0) += v;
        }
        ws_detail.write_with_format(excel_row, 6, g_formula, &qty_fmt).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(excel_row, 7, row.var_name.as_str(), &center_fmt).map_err(|e| e.to_string())?;

        var_cell_map.insert(ev.seq_label.clone(), g_cell.clone());
        let vn = row.var_name.trim();
        if !vn.is_empty() { var_cell_map.insert(vn.to_string(), g_cell); }
        excel_row += 1;
    }

    ws_summary.merge_range(0, 0, 0, 4, &format!("{} - 工程量分类汇总表", doc.project_name), &title_fmt).map_err(|e| e.to_string())?;
    let sum_headers = ["序号", "专业", "项目名称", "合计工程量", "单位"];
    let sum_widths = [8.0, 12.0, 32.0, 18.0, 10.0];
    for (col, (h, w)) in sum_headers.iter().zip(sum_widths.iter()).enumerate() {
        ws_summary.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }
    let mut s_row: u32 = 2;
    for (idx, ((spec, name, unit), pre_sum)) in summary_items.iter().enumerate() {
        ws_summary.write_with_format(s_row, 0, (idx + 1) as i64, &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 1, spec.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 2, name.as_str(), &text_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 3, *pre_sum, &qty_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 4, unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        s_row += 1;
    }

    workbook.push_worksheet(ws_detail);
    workbook.push_worksheet(ws_summary);
    workbook.save(path).map_err(|e| format!("保存 Excel 失败: {e}"))?;
    Ok(())
}