use gcsp_core::formula::{parse_formula, to_excel_formula};
use gcsp_core::{evaluate_sheet, ProjectDoc, RowKind};
use rust_xlsxwriter::*;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

fn sanitize_sheet_name(raw: &str, used: &mut HashSet<String>, fallback_idx: usize) -> String {
    let mut cleaned: String = raw
        .chars()
        .map(|c| match c { '\\' | '/' | '?' | '*' | '[' | ']' | ':' => '_', _ => c })
        .collect();
    if cleaned.trim().is_empty() || cleaned == "工程量总汇总表" {
        cleaned = format!("计算表_{fallback_idx}");
    }
    let mut base: String = cleaned.chars().take(28).collect();
    let mut candidate = base.clone();
    let mut n = 2;
    while !used.insert(candidate.clone()) {
        base = cleaned.chars().take(24).collect();
        candidate = format!("{base}_{n}");
        n += 1;
    }
    candidate
}

pub fn export_to_xlsx(doc: &ProjectDoc, path: &Path) -> Result<(), String> {
    let mut workbook = Workbook::new();
    let title_fmt = Format::new().set_bold().set_font_size(14).set_align(FormatAlign::Center);
    let header_fmt = Format::new()
        .set_bold().set_background_color(Color::RGB(0x1F4E78)).set_font_color(Color::White)
        .set_border(FormatBorder::Thin).set_align(FormatAlign::Center).set_align(FormatAlign::VerticalCenter);
    let section_fmt = Format::new().set_bold().set_background_color(Color::RGB(0xE8F1FA)).set_border(FormatBorder::Thin);
    let text_fmt = Format::new().set_border(FormatBorder::Thin);
    let center_fmt = Format::new().set_border(FormatBorder::Thin).set_align(FormatAlign::Center);
    let num_fmt = Format::new().set_border(FormatBorder::Thin).set_num_format("0.000");
    let subtotal_fmt = Format::new()
        .set_bold().set_border(FormatBorder::Thin).set_background_color(Color::RGB(0xF5F7FA)).set_num_format("0.000");

    let mut ws_summary = Worksheet::new();
    ws_summary.set_name("工程量总汇总表").map_err(|e| e.to_string())?;
    let mut used_names = HashSet::from(["工程量总汇总表".to_string()]);
    let mut summary_items: BTreeMap<(String, String, String, String), (u32, f64)> = BTreeMap::new();
    let mut detail_sheets = Vec::new();

    for (s_idx, sheet) in doc.sheets.iter().enumerate() {
        let excel_sheet_name = sanitize_sheet_name(&sheet.sheet_name, &mut used_names, s_idx + 1);
        let evals = evaluate_sheet(sheet, doc.expr_decimals, doc.total_decimals);
        let mut ws = Worksheet::new();
        ws.set_name(&excel_sheet_name).map_err(|e| e.to_string())?;
        ws.merge_range(0, 0, 0, 9, &format!("{} - {}", doc.project_name, sheet.sheet_name), &title_fmt).map_err(|e| e.to_string())?;
        ws.set_row_height(0, 28).map_err(|e| e.to_string())?;

        let headers = ["序号", "专业", "变量名", "构件 / 项目名称", "计算式（含注释）", "算式结果(公式)", "数量/系数", "工程量小计(公式)", "单位", "备注"];
        let widths = [7.0, 10.0, 10.0, 24.0, 40.0, 16.0, 12.0, 18.0, 8.0, 22.0];
        for (col, (h, w)) in headers.iter().zip(widths.iter()).enumerate() {
            ws.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
            ws.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
        }
        ws.set_row_height(1, 24).map_err(|e| e.to_string())?;
        ws.set_freeze_panes(2, 0).map_err(|e| e.to_string())?;

        let mut var_cell_map: HashMap<String, String> = HashMap::new();
        let mut seq = 0usize;
        let mut excel_row: u32 = 2;
        let mut local_sums: BTreeMap<(String, String, String), f64> = BTreeMap::new();

        for (row, ev) in sheet.rows.iter().zip(evals.iter()) {
            match row.kind {
                RowKind::Section => {
                    ws.merge_range(excel_row, 0, excel_row, 9, &row.name, &section_fmt).map_err(|e| e.to_string())?;
                    ws.set_row_height(excel_row, 22).map_err(|e| e.to_string())?;
                    excel_row += 1;
                }
                RowKind::Note => {
                    ws.merge_range(excel_row, 0, excel_row, 9, &row.name, &text_fmt).map_err(|e| e.to_string())?;
                    excel_row += 1;
                }
                RowKind::Normal => {
                    seq += 1;
                    let r1_idx = excel_row + 1;
                    let (f_cell, g_cell, h_cell) = (format!("F{r1_idx}"), format!("G{r1_idx}"), format!("H{r1_idx}"));
                    ws.write_with_format(excel_row, 0, seq as i64, &center_fmt).map_err(|e| e.to_string())?;
                    ws.write_with_format(excel_row, 1, row.specialty.label(), &center_fmt).map_err(|e| e.to_string())?;
                    ws.write_with_format(excel_row, 2, row.var_name.as_str(), &center_fmt).map_err(|e| e.to_string())?;
                    ws.write_with_format(excel_row, 3, row.name.as_str(), &text_fmt).map_err(|e| e.to_string())?;
                    ws.write_with_format(excel_row, 4, row.formula.as_str(), &text_fmt).map_err(|e| e.to_string())?;

                    let f_formula_str = match parse_formula(&row.formula) {
                        Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map).map(|s| format!("={s}"))
                            .unwrap_or_else(|_| ev.expr_value.as_ref().map(|v| format!("{v}")).unwrap_or_else(|_| "0".into())),
                        _ => "0".into(),
                    };
                    let mut f_formula = Formula::new(&f_formula_str);
                    if let Ok(v) = ev.expr_value { f_formula = f_formula.set_result(format!("{v}")); }
                    ws.write_with_format(excel_row, 5, f_formula, &num_fmt).map_err(|e| e.to_string())?;

                    let g_formula_str = match parse_formula(&row.count_expr) {
                        Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map).map(|s| format!("={s}"))
                            .unwrap_or_else(|_| ev.count_value.as_ref().map(|v| format!("{v}")).unwrap_or_else(|_| "1".into())),
                        _ => "1".into(),
                    };
                    let mut g_formula = Formula::new(&g_formula_str);
                    if let Ok(v) = ev.count_value { g_formula = g_formula.set_result(format!("{v}")); }
                    ws.write_with_format(excel_row, 6, g_formula, &num_fmt).map_err(|e| e.to_string())?;

                    let mut h_formula = Formula::new(&format!("=ROUND({f_cell}*{g_cell},{})", doc.total_decimals));
                    if let Ok(v) = ev.subtotal {
                        h_formula = h_formula.set_result(format!("{v}"));
                        *local_sums.entry((row.specialty.label().to_string(), row.name.clone(), row.unit.clone())).or_insert(0.0) += v;
                    }
                    ws.write_with_format(excel_row, 7, h_formula, &subtotal_fmt).map_err(|e| e.to_string())?;
                    ws.write_with_format(excel_row, 8, row.unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
                    ws.write_with_format(excel_row, 9, row.note.as_str(), &text_fmt).map_err(|e| e.to_string())?;

                    var_cell_map.insert(format!("R{seq}"), h_cell.clone());
                    let vn = row.var_name.trim();
                    if !vn.is_empty() { var_cell_map.insert(vn.to_string(), h_cell); }
                    excel_row += 1;
                }
            }
        }

        let last_row = excel_row.max(3);
        for ((spec, name, unit), sum_val) in local_sums {
            summary_items.insert((excel_sheet_name.clone(), spec, name, unit), (last_row, sum_val));
        }
        detail_sheets.push(ws);
    }

    ws_summary.merge_range(0, 0, 0, 5, &format!("{} - 工程量分类总汇总表", doc.project_name), &title_fmt).map_err(|e| e.to_string())?;
    ws_summary.set_row_height(0, 28).map_err(|e| e.to_string())?;
    let sum_headers = ["序号", "所属计算表", "专业", "构件 / 项目名称", "合计工程量(动态公式)", "单位"];
    let sum_widths = [8.0, 22.0, 12.0, 30.0, 22.0, 10.0];
    for (col, (h, w)) in sum_headers.iter().zip(sum_widths.iter()).enumerate() {
        ws_summary.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }

    let mut s_row: u32 = 2;
    for (idx, ((sheet_tab, spec, name, unit), (last_r, pre_sum))) in summary_items.iter().enumerate() {
        let r1 = s_row + 1;
        ws_summary.write_with_format(s_row, 0, (idx + 1) as i64, &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 1, sheet_tab.as_str(), &text_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 2, spec.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 3, name.as_str(), &text_fmt).map_err(|e| e.to_string())?;
        let sumifs = format!(
            "=SUMIFS('{sheet_tab}'!$H$3:$H${last_r},'{sheet_tab}'!$B$3:$B${last_r},C{r1},'{sheet_tab}'!$D$3:$D${last_r},D{r1},'{sheet_tab}'!$I$3:$I${last_r},F{r1})"
        );
        let f_sum = Formula::new(&sumifs).set_result(format!("{pre_sum:.3}"));
        ws_summary.write_with_format(s_row, 4, f_sum, &subtotal_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 5, unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        s_row += 1;
    }

    workbook.push_worksheet(ws_summary);
    for ws in detail_sheets { workbook.push_worksheet(ws); }
    workbook.save(path).map_err(|e| format!("保存 Excel 失败: {e}"))?;
    Ok(())
}