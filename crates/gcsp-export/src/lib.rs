use gcsp_core::formula::{parse_formula, to_excel_formula};
use gcsp_core::{evaluate_project, ProjectDoc, RowKind, Specialty};
use rust_xlsxwriter::*;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

pub fn export_to_xlsx(doc: &ProjectDoc, path: &Path) -> Result<(), String> {
    let evals = evaluate_project(doc);
    let mut workbook = Workbook::new();

    let title_fmt = Format::new().set_bold().set_font_size(14).set_align(FormatAlign::Center);
    let header_fmt = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0x1F4E78))
        .set_font_color(Color::White)
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Center)
        .set_align(FormatAlign::VerticalCenter);
    let section_fmt = Format::new()
        .set_bold()
        .set_background_color(Color::RGB(0xE8F1FA))
        .set_border(FormatBorder::Thin);
    let text_fmt = Format::new().set_border(FormatBorder::Thin);
    let center_fmt = Format::new().set_border(FormatBorder::Thin).set_align(FormatAlign::Center);
    let num_fmt = Format::new().set_border(FormatBorder::Thin).set_num_format("0.000");
    let subtotal_fmt = Format::new()
        .set_bold()
        .set_border(FormatBorder::Thin)
        .set_background_color(Color::RGB(0xF5F7FA))
        .set_num_format("0.000");

    let mut ws_summary = Worksheet::new();
    ws_summary.set_name("工程量汇总表").map_err(|e| e.to_string())?;

    let mut ws_detail = Worksheet::new();
    ws_detail.set_name("工程量计算书明细").map_err(|e| e.to_string())?;

    ws_detail
        .merge_range(0, 0, 0, 9, &format!("{} - 工程量计算书", doc.project_name), &title_fmt)
        .map_err(|e| e.to_string())?;
    ws_detail.set_row_height(0, 28).map_err(|e| e.to_string())?;

    let headers = [
        "序号", "专业", "变量名", "构件 / 项目名称", "计算式（含注释）",
        "算式结果(公式)", "数量/系数", "工程量小计(公式)", "单位", "备注",
    ];
    let widths = [7.0, 10.0, 10.0, 24.0, 40.0, 16.0, 12.0, 18.0, 8.0, 22.0];
    for (col, (h, w)) in headers.iter().zip(widths.iter()).enumerate() {
        ws_detail.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_detail.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }
    ws_detail.set_row_height(1, 24).map_err(|e| e.to_string())?;
    ws_detail.set_freeze_panes(2, 0).map_err(|e| e.to_string())?;

    let mut var_cell_map: HashMap<String, String> = HashMap::new();
    let mut seq = 0usize;
    let mut excel_row: u32 = 2;
    let mut summary_keys: BTreeMap<(String, String, String), f64> = BTreeMap::new();

    for (row, ev) in doc.rows.iter().zip(evals.iter()) {
        match row.kind {
            RowKind::Section => {
                ws_detail.merge_range(excel_row, 0, excel_row, 9, &row.name, &section_fmt).map_err(|e| e.to_string())?;
                ws_detail.set_row_height(excel_row, 22).map_err(|e| e.to_string())?;
                excel_row += 1;
            }
            RowKind::Note => {
                ws_detail.merge_range(excel_row, 0, excel_row, 9, &row.name, &text_fmt).map_err(|e| e.to_string())?;
                excel_row += 1;
            }
            RowKind::Normal => {
                seq += 1;
                let r1_idx = excel_row + 1;
                let f_cell = format!("F{r1_idx}");
                let g_cell = format!("G{r1_idx}");
                let h_cell = format!("H{r1_idx}");

                ws_detail.write_with_format(excel_row, 0, seq as i64, &center_fmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 1, row.specialty.label(), &center_fmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 2, row.var_name.as_str(), &center_fmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 3, row.name.as_str(), &text_fmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 4, row.formula.as_str(), &text_fmt).map_err(|e| e.to_string())?;

                let f_formula_str = match parse_formula(&row.formula) {
                    Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map)
                        .map(|s| format!("={s}"))
                        .unwrap_or_else(|_| ev.expr_value.as_ref().map(|v| format!("{v}")).unwrap_or_else(|_| "0".into())),
                    _ => "0".into(),
                };
                let mut f_formula = Formula::new(&f_formula_str);
                if let Ok(v) = ev.expr_value {
                    f_formula = f_formula.set_result(format!("{v}"));
                }
                ws_detail.write_with_format(excel_row, 5, f_formula, &num_fmt).map_err(|e| e.to_string())?;

                let g_formula_str = match parse_formula(&row.count_expr) {
                    Ok(Some(ast)) => to_excel_formula(&ast, &var_cell_map)
                        .map(|s| format!("={s}"))
                        .unwrap_or_else(|_| ev.count_value.as_ref().map(|v| format!("{v}")).unwrap_or_else(|_| "1".into())),
                    _ => "1".into(),
                };
                let mut g_formula = Formula::new(&g_formula_str);
                if let Ok(v) = ev.count_value {
                    g_formula = g_formula.set_result(format!("{v}"));
                }
                ws_detail.write_with_format(excel_row, 6, g_formula, &num_fmt).map_err(|e| e.to_string())?;

                let h_formula_str = format!("=ROUND({f_cell}*{g_cell},{})", doc.total_decimals);
                let mut h_formula = Formula::new(&h_formula_str);
                if let Ok(v) = ev.subtotal {
                    h_formula = h_formula.set_result(format!("{v}"));
                    let key = (row.specialty.label().to_string(), row.name.clone(), row.unit.clone());
                    *summary_keys.entry(key).or_insert(0.0) += v;
                }
                ws_detail.write_with_format(excel_row, 7, h_formula, &subtotal_fmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 8, row.unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
                ws_detail.write_with_format(excel_row, 9, row.note.as_str(), &text_fmt).map_err(|e| e.to_string())?;

                var_cell_map.insert(format!("R{seq}"), h_cell.clone());
                let vn = row.var_name.trim();
                if !vn.is_empty() {
                    var_cell_map.insert(vn.to_string(), h_cell);
                }
                excel_row += 1;
            }
        }
    }

    let detail_last_row = excel_row.max(3);

    ws_summary
        .merge_range(0, 0, 0, 4, &format!("{} - 工程量分类汇总表", doc.project_name), &title_fmt)
        .map_err(|e| e.to_string())?;
    ws_summary.set_row_height(0, 28).map_err(|e| e.to_string())?;

    let sum_headers = ["序号", "所属专业", "构件 / 项目名称", "合计工程量(动态关联)", "单位"];
    let sum_widths = [8.0, 14.0, 32.0, 22.0, 10.0];
    for (col, (h, w)) in sum_headers.iter().zip(sum_widths.iter()).enumerate() {
        ws_summary.set_column_width(col as u16, *w).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(1, col as u16, *h, &header_fmt).map_err(|e| e.to_string())?;
    }

    let mut s_row: u32 = 2;
    for (idx, ((spec, name, unit), pre_sum)) in summary_keys.iter().enumerate() {
        let r1 = s_row + 1;
        ws_summary.write_with_format(s_row, 0, (idx + 1) as i64, &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 1, spec.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 2, name.as_str(), &text_fmt).map_err(|e| e.to_string())?;

        let sumifs = format!(
            "=SUMIFS('工程量计算书明细'!$H$3:$H${detail_last_row},'工程量计算书明细'!$B$3:$B${detail_last_row},B{r1},'工程量计算书明细'!$D$3:$D${detail_last_row},C{r1},'工程量计算书明细'!$I$3:$I${detail_last_row},E{r1})"
        );
        let f_sum = Formula::new(&sumifs).set_result(format!("{pre_sum:.3}"));
        ws_summary.write_with_format(s_row, 3, f_sum, &subtotal_fmt).map_err(|e| e.to_string())?;
        ws_summary.write_with_format(s_row, 4, unit.as_str(), &center_fmt).map_err(|e| e.to_string())?;
        s_row += 1;
    }

    let _ = Specialty::all();
    workbook.push_worksheet(ws_summary);
    workbook.push_worksheet(ws_detail);
    workbook.save(path).map_err(|e| format!("保存 Excel 失败: {e}"))?;
    Ok(())
}