#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gcsp_core::templates::builtin_templates;
use gcsp_core::{evaluate_project, formula, CalcRow, ProjectDoc, RowKind, Specialty};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use windows_reactor::*;

#[derive(Clone)]
enum AppMsg {
    FilterSpecialty(Option<String>),
    NewProject,
    PickOpenProject,
    ProjectOpened(Result<(PathBuf, ProjectDoc), String>),
    SaveProject,
    PickSaveProject,
    ProjectSaved(Result<PathBuf, String>),
    PickExportXlsx,
    XlsxExported(Result<PathBuf, String>),

    SelectRow(Option<usize>),
    EditName(String),
    EditVarName(String),
    EditFormula(String),
    EditCount(String),
    EditUnit(String),
    EditNote(String),
    SetEditSpecialty(Specialty),
    SetEditUnitQuick(&'static str),

    AddNewRow,
    UpdateSelectedRow,
    DuplicateSelectedRow,
    InsertSectionRow,
    MoveRowUp,
    MoveRowDown,
    DeleteSelectedRow,
    ApplyTemplate(usize),
}

fn msg_filter_specialty(s: Option<Rc<str>>) -> AppMsg {
    AppMsg::FilterSpecialty(s.map(|v| v.to_string()))
}
fn msg_edit_name(s: Rc<str>) -> AppMsg {
    AppMsg::EditName(s.to_string())
}
fn msg_edit_var_name(s: Rc<str>) -> AppMsg {
    AppMsg::EditVarName(s.to_string())
}
fn msg_edit_formula(s: Rc<str>) -> AppMsg {
    AppMsg::EditFormula(s.to_string())
}
fn msg_edit_count(s: Rc<str>) -> AppMsg {
    AppMsg::EditCount(s.to_string())
}
fn msg_edit_unit(s: Rc<str>) -> AppMsg {
    AppMsg::EditUnit(s.to_string())
}
fn msg_edit_note(s: Rc<str>) -> AppMsg {
    AppMsg::EditNote(s.to_string())
}

struct DraftRow {
    specialty: Specialty,
    var_name: String,
    name: String,
    formula: String,
    count_expr: String,
    unit: String,
    note: String,
}

impl Default for DraftRow {
    fn default() -> Self {
        Self {
            specialty: Specialty::Civil,
            var_name: String::new(),
            name: String::new(),
            formula: String::new(),
            count_expr: "1".into(),
            unit: "m²".into(),
            note: String::new(),
        }
    }
}

struct GcspApp {
    doc: ProjectDoc,
    current_file: Option<PathBuf>,
    filter: Option<Specialty>,
    selected_visible_idx: Option<usize>,
    draft: DraftRow,
    status_text: String,
}

impl GcspApp {
    fn visible_indices(&self) -> Vec<usize> {
        self.doc
            .rows
            .iter()
            .enumerate()
            .filter_map(|(idx, r)| match self.filter {
                None => Some(idx),
                Some(spec) if r.specialty == spec => Some(idx),
                _ => None,
            })
            .collect()
    }

    fn selected_doc_idx(&self) -> Option<usize> {
        let vis = self.visible_indices();
        self.selected_visible_idx.and_then(|v| vis.get(v).copied())
    }

    fn load_row_into_draft(&mut self, doc_idx: usize) {
        if let Some(row) = self.doc.rows.get(doc_idx) {
            self.draft = DraftRow {
                specialty: row.specialty,
                var_name: row.var_name.clone(),
                name: row.name.clone(),
                formula: row.formula.clone(),
                count_expr: row.count_expr.clone(),
                unit: row.unit.clone(),
                note: row.note.clone(),
            };
        }
    }

    fn build_row_from_draft(&self) -> CalcRow {
        CalcRow {
            kind: RowKind::Normal,
            specialty: self.draft.specialty,
            var_name: self.draft.var_name.trim().to_string(),
            name: self.draft.name.trim().to_string(),
            formula: self.draft.formula.trim().to_string(),
            count_expr: if self.draft.count_expr.trim().is_empty() {
                "1".into()
            } else {
                self.draft.count_expr.trim().to_string()
            },
            unit: self.draft.unit.trim().to_string(),
            note: self.draft.note.trim().to_string(),
        }
    }

    fn preview_draft(&self) -> String {
        let cleaned = match formula::preprocess_formula(&self.draft.formula) {
            Ok(s) => s,
            Err(e) => return format!("语法提示: {e}"),
        };
        if cleaned.is_empty() && self.draft.name.trim().is_empty() {
            return "提示: 支持 [注释]、5%、SIND(30)、PRISMOID(...)、R1/变量引用".into();
        }
        let mut temp_doc = self.doc.clone();
        let draft_row = self.build_row_from_draft();
        let target_idx = if let Some(idx) = self.selected_doc_idx() {
            temp_doc.rows[idx] = draft_row;
            idx
        } else {
            temp_doc.rows.push(draft_row);
            temp_doc.rows.len() - 1
        };
        let evals = evaluate_project(&temp_doc);
        if let Some(ev) = evals.get(target_idx) {
            match (&ev.expr_value, &ev.subtotal) {
                (Ok(expr_v), Ok(sub_v)) => {
                    format!("去注释式: {cleaned}  |  单件={expr_v:.4}  小计={sub_v:.3} {}", self.draft.unit)
                }
                (Err(e), _) => format!("公式错误: {e}"),
                (_, Err(e)) => format!("计算错误: {e}"),
            }
        } else {
            String::new()
        }
    }
}

impl Component for GcspApp {
    type Input = ();
    type Message = AppMsg;

    fn create(_input: &(), _context: &ComponentContext<Self>) -> Self {
        let mut app = Self {
            doc: ProjectDoc::default(),
            current_file: None,
            filter: None,
            selected_visible_idx: Some(1),
            draft: DraftRow::default(),
            status_text: "就绪 - 已加载示例计算书（WinUI 3 自包含版）".into(),
        };
        app.load_row_into_draft(1);
        app
    }

    fn update(&mut self, message: AppMsg, context: &ComponentContext<Self>) {
        match message {
            AppMsg::FilterSpecialty(label) => {
                self.filter = match label.as_deref() {
                    Some("土建") => Some(Specialty::Civil),
                    Some("水电安装") => Some(Specialty::Mep),
                    Some("装修") => Some(Specialty::Decoration),
                    Some("钢筋") => Some(Specialty::Rebar),
                    _ => None,
                };
                self.selected_visible_idx = None;
            }
            AppMsg::NewProject => {
                self.doc = ProjectDoc { rows: Vec::new(), ..Default::default() };
                self.current_file = None;
                self.selected_visible_idx = None;
                self.draft = DraftRow::default();
                self.status_text = "已新建空白工程计算书".into();
            }
            AppMsg::PickOpenProject => {
                context.spawn_background(|_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("打开工程算盘文件")
                        .add_filter("工程算盘文件", &["gcsp", "json"])
                        .pick_file();
                    match picked {
                        Some(path) => match std::fs::read_to_string(&path) {
                            Ok(txt) => match serde_json::from_str::<ProjectDoc>(&txt) {
                                Ok(doc) => AppMsg::ProjectOpened(Ok((path, doc))),
                                Err(e) => AppMsg::ProjectOpened(Err(format!("解析工程文件失败: {e}"))),
                            },
                            Err(e) => AppMsg::ProjectOpened(Err(format!("读取文件失败: {e}"))),
                        },
                        None => AppMsg::ProjectOpened(Err("已取消打开".into())),
                    }
                });
            }
            AppMsg::ProjectOpened(Ok((path, doc))) => {
                self.doc = doc;
                self.current_file = Some(path.clone());
                self.selected_visible_idx = None;
                self.status_text = format!("已打开: {}", path.display());
            }
            AppMsg::ProjectOpened(Err(e)) => { self.status_text = e; }
            AppMsg::SaveProject => {
                if let Some(path) = self.current_file.clone() {
                    match serde_json::to_string_pretty(&self.doc) {
                        Ok(json) => match std::fs::write(&path, json) {
                            Ok(_) => self.status_text = format!("已保存: {}", path.display()),
                            Err(e) => self.status_text = format!("保存失败: {e}"),
                        },
                        Err(e) => self.status_text = format!("序列化失败: {e}"),
                    }
                } else {
                    self.update(AppMsg::PickSaveProject, context);
                }
            }
            AppMsg::PickSaveProject => {
                let json = serde_json::to_string_pretty(&self.doc).unwrap_or_default();
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("保存工程算盘文件")
                        .add_filter("工程算盘文件", &["gcsp"])
                        .set_file_name("新建工程计算书.gcsp")
                        .save_file();
                    match picked {
                        Some(path) => match std::fs::write(&path, json) {
                            Ok(_) => AppMsg::ProjectSaved(Ok(path)),
                            Err(e) => AppMsg::ProjectSaved(Err(format!("保存失败: {e}"))),
                        },
                        None => AppMsg::ProjectSaved(Err("已取消保存".into())),
                    }
                });
            }
            AppMsg::ProjectSaved(Ok(path)) => {
                self.current_file = Some(path.clone());
                self.status_text = format!("工程已保存至: {}", path.display());
            }
            AppMsg::ProjectSaved(Err(e)) => { self.status_text = e; }
            AppMsg::PickExportXlsx => {
                let doc_clone = self.doc.clone();
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导出带公式 Excel 计算书")
                        .add_filter("Excel 工作簿", &["xlsx"])
                        .set_file_name(format!("{}.xlsx", doc_clone.project_name))
                        .save_file();
                    match picked {
                        Some(path) => match gcsp_export::export_to_xlsx(&doc_clone, &path) {
                            Ok(_) => AppMsg::XlsxExported(Ok(path)),
                            Err(e) => AppMsg::XlsxExported(Err(e)),
                        },
                        None => AppMsg::XlsxExported(Err("已取消导出".into())),
                    }
                });
            }
            AppMsg::XlsxExported(Ok(path)) => {
                self.status_text = format!("Excel 已导出(含动态公式): {}", path.display());
            }
            AppMsg::XlsxExported(Err(e)) => { self.status_text = e; }
            AppMsg::SelectRow(vis_idx) => {
                self.selected_visible_idx = vis_idx;
                if let Some(doc_idx) = self.selected_doc_idx() {
                    self.load_row_into_draft(doc_idx);
                }
            }
            AppMsg::EditName(s) => self.draft.name = s,
            AppMsg::EditVarName(s) => self.draft.var_name = s,
            AppMsg::EditFormula(s) => self.draft.formula = s,
            AppMsg::EditCount(s) => self.draft.count_expr = s,
            AppMsg::EditUnit(s) => self.draft.unit = s,
            AppMsg::EditNote(s) => self.draft.note = s,
            AppMsg::SetEditSpecialty(sp) => self.draft.specialty = sp,
            AppMsg::SetEditUnitQuick(u) => self.draft.unit = u.to_string(),
            AppMsg::AddNewRow => {
                if self.draft.name.trim().is_empty() && self.draft.formula.trim().is_empty() {
                    self.status_text = "请至少填写项目名称或计算式".into();
                    return;
                }
                let row = self.build_row_from_draft();
                self.doc.rows.push(row);
                self.draft.var_name.clear();
                self.draft.name.clear();
                self.draft.formula.clear();
                self.draft.count_expr = "1".into();
                self.draft.note.clear();
                self.status_text = "已添加新算量行".into();
            }
            AppMsg::UpdateSelectedRow => {
                if let Some(doc_idx) = self.selected_doc_idx() {
                    let existing_kind = self.doc.rows[doc_idx].kind;
                    let mut updated = self.build_row_from_draft();
                    updated.kind = existing_kind;
                    self.doc.rows[doc_idx] = updated;
                    self.status_text = format!("已更新第 {} 行", doc_idx + 1);
                } else {
                    self.status_text = "请先在上方列表选中要修改的行".into();
                }
            }
            AppMsg::DuplicateSelectedRow => {
                if let Some(doc_idx) = self.selected_doc_idx() {
                    let mut copy = self.doc.rows[doc_idx].clone();
                    copy.var_name.clear();
                    self.doc.rows.insert(doc_idx + 1, copy);
                    self.status_text = "已复制当前行到下方".into();
                }
            }
            AppMsg::InsertSectionRow => {
                let title = if self.draft.name.trim().is_empty() {
                    "新分部工程".to_string()
                } else {
                    self.draft.name.trim().to_string()
                };
                let sec = CalcRow::new_section(self.draft.specialty, title);
                if let Some(doc_idx) = self.selected_doc_idx() {
                    self.doc.rows.insert(doc_idx + 1, sec);
                } else {
                    self.doc.rows.push(sec);
                }
                self.status_text = "已插入分部标题行".into();
            }
            AppMsg::MoveRowUp => {
                if let Some(doc_idx) = self.selected_doc_idx() {
                    if doc_idx > 0 {
                        self.doc.rows.swap(doc_idx, doc_idx - 1);
                        self.load_row_into_draft(doc_idx - 1);
                        self.status_text = "已上移当前行".into();
                    }
                }
            }
            AppMsg::MoveRowDown => {
                if let Some(doc_idx) = self.selected_doc_idx() {
                    if doc_idx + 1 < self.doc.rows.len() {
                        self.doc.rows.swap(doc_idx, doc_idx + 1);
                        self.load_row_into_draft(doc_idx + 1);
                        self.status_text = "已下移当前行".into();
                    }
                }
            }
            AppMsg::DeleteSelectedRow => {
                if let Some(doc_idx) = self.selected_doc_idx() {
                    self.doc.rows.remove(doc_idx);
                    self.selected_visible_idx = None;
                    self.status_text = "已删除选中行".into();
                }
            }
            AppMsg::ApplyTemplate(tpl_idx) => {
                let tpls = builtin_templates();
                if let Some(t) = tpls.get(tpl_idx) {
                    self.draft.specialty = t.specialty;
                    self.draft.name = t.default_name.into();
                    self.draft.formula = t.formula.into();
                    self.draft.count_expr = t.count_expr.into();
                    self.draft.unit = t.unit.into();
                    self.draft.note = t.note.into();
                    self.status_text = format!("已载入模板【{}】，修改尺寸后点“添加新行”即可", t.title);
                }
            }
        }
    }

    fn view(&self, _input: &(), context: &mut ViewContext<Self>) -> View {
        let evals = evaluate_project(&self.doc);
        let visible = self.visible_indices();

        let file_bar = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(8.0)
            .children((
                Button::new().content("新建").on_click(context.message(AppMsg::NewProject)),
                Button::new().content("打开 (.gcsp)").on_click(context.message(AppMsg::PickOpenProject)),
                Button::new().content("保存").on_click(context.message(AppMsg::SaveProject)),
                Button::new().content("另存为").on_click(context.message(AppMsg::PickSaveProject)),
                Button::new().content("导出真公式 Excel (.xlsx)").on_click(context.message(AppMsg::PickExportXlsx)),
            ));

        let spec_selector = SelectorBar::new()
            .keyed_items([
                keyed("all", SelectorBarItem::new().text("全部")),
                keyed("civil", SelectorBarItem::new().text("土建")),
                keyed("mep", SelectorBarItem::new().text("水电安装")),
                keyed("deco", SelectorBarItem::new().text("装修")),
                keyed("rebar", SelectorBarItem::new().text("钢筋")),
            ])
            .on_selected_text_changed(context.callback(msg_filter_specialty));

        let tpl_buttons: Vec<View> = builtin_templates()
            .iter()
            .enumerate()
            .map(|(i, t)| {
                Button::new()
                    .content(t.title)
                    .on_click(context.message(AppMsg::ApplyTemplate(i)))
                    .into()
            })
            .collect();

        let template_bar = ScrollViewer::new()
            .horizontal_scroll_bar_visibility(ScrollBarVisibility::Auto)
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Disabled)
            .content(
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .children(tpl_buttons),
            );

        let list_header = Grid::new()
            .columns([
                GridLength::Pixel(64.0),
                GridLength::Pixel(76.0),
                GridLength::Pixel(90.0),
                GridLength::Pixel(180.0),
                GridLength::Star(1.0),
                GridLength::Pixel(95.0),
                GridLength::Pixel(140.0),
            ])
            .margin(Thickness::new(12.0, 6.0, 12.0, 6.0))
            .children((
                TextBlock::new().text("序号").grid_column(0),
                TextBlock::new().text("专业").grid_column(1),
                TextBlock::new().text("变量").grid_column(2),
                TextBlock::new().text("构件 / 项目名称").grid_column(3),
                TextBlock::new().text("计算式（支持 [注释] 与跨行引用）").grid_column(4),
                TextBlock::new().text("数量/系数").grid_column(5),
                TextBlock::new().text("小计结果").grid_column(6),
            ));

        let list_items: Vec<DataItem> = visible
            .iter()
            .enumerate()
            .map(|(vis_slot, &doc_idx)| {
                let row = &self.doc.rows[doc_idx];
                let ev = &evals[doc_idx];
                let slot_key = format!("slot-{vis_slot}");
                if row.kind == RowKind::Section {
                    let banner = Grid::new()
                        .margin(Thickness::new(8.0, 6.0, 8.0, 6.0))
                        .children((TextBlock::new()
                            .text(format!("▎ {}  [{}]", row.name, row.specialty.label())),));
                    return DataItem::new(slot_key, &row.name).content(banner);
                }

                let sub_str = match &ev.subtotal {
                    Ok(v) => format!("{v:.3} {}", row.unit),
                    Err(_) => "公式有误!".into(),
                };
                let seq_str = format!("R{}", ev.seq_label);

                let row_grid = Grid::new()
                    .columns([
                        GridLength::Pixel(64.0),
                        GridLength::Pixel(76.0),
                        GridLength::Pixel(90.0),
                        GridLength::Pixel(180.0),
                        GridLength::Star(1.0),
                        GridLength::Pixel(95.0),
                        GridLength::Pixel(140.0),
                    ])
                    .margin(Thickness::new(4.0, 4.0, 4.0, 4.0))
                    .children((
                        TextBlock::new().text(seq_str).grid_column(0),
                        TextBlock::new().text(row.specialty.label()).grid_column(1),
                        TextBlock::new().text(row.var_name.as_str()).grid_column(2),
                        TextBlock::new().text(row.name.as_str()).grid_column(3),
                        TextBlock::new().text(row.formula.as_str()).grid_column(4),
                        TextBlock::new().text(row.count_expr.as_str()).grid_column(5),
                        TextBlock::new().text(sub_str).grid_column(6),
                    ));
                DataItem::new(slot_key, &row.name).content(row_grid)
            })
            .collect();

        let list_view = ListView::new()
            .items(list_items)
            .on_selection_changed(context.callback(AppMsg::SelectRow));

        let spec_btns = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(4.0)
            .children((
                Button::new().content("土建").on_click(context.message(AppMsg::SetEditSpecialty(Specialty::Civil))),
                Button::new().content("安装").on_click(context.message(AppMsg::SetEditSpecialty(Specialty::Mep))),
                Button::new().content("装修").on_click(context.message(AppMsg::SetEditSpecialty(Specialty::Decoration))),
                Button::new().content("钢筋").on_click(context.message(AppMsg::SetEditSpecialty(Specialty::Rebar))),
            ));

        let edit_row1 = Grid::new()
            .columns([
                GridLength::Star(2.0),
                GridLength::Pixel(120.0),
                GridLength::Auto,
                GridLength::Pixel(140.0),
                GridLength::Pixel(80.0),
            ])
            .column_spacing(8.0)
            .children((
                TextBox::new()
                    .placeholder_text("构件/项目名称（如：一层外墙砌筑）")
                    .text(self.draft.name.as_str())
                    .on_text_changed(context.callback(msg_edit_name))
                    .grid_column(0),
                TextBox::new()
                    .placeholder_text("变量名(可选)")
                    .text(self.draft.var_name.as_str())
                    .on_text_changed(context.callback(msg_edit_var_name))
                    .grid_column(1),
                spec_btns.grid_column(2),
                TextBox::new()
                    .placeholder_text("数量/系数")
                    .text(self.draft.count_expr.as_str())
                    .on_text_changed(context.callback(msg_edit_count))
                    .grid_column(3),
                TextBox::new()
                    .placeholder_text("单位")
                    .text(self.draft.unit.as_str())
                    .on_text_changed(context.callback(msg_edit_unit))
                    .grid_column(4),
            ));

        let unit_quick = StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(4.0)
            .children((
                Button::new().content("m²").on_click(context.message(AppMsg::SetEditUnitQuick("m²"))),
                Button::new().content("m³").on_click(context.message(AppMsg::SetEditUnitQuick("m³"))),
                Button::new().content("m").on_click(context.message(AppMsg::SetEditUnitQuick("m"))),
                Button::new().content("kg").on_click(context.message(AppMsg::SetEditUnitQuick("kg"))),
                Button::new().content("t").on_click(context.message(AppMsg::SetEditUnitQuick("t"))),
                Button::new().content("个").on_click(context.message(AppMsg::SetEditUnitQuick("个"))),
            ));

        let edit_row2 = Grid::new()
            .columns([GridLength::Star(1.0), GridLength::Auto])
            .column_spacing(8.0)
            .children((
                TextBox::new()
                    .placeholder_text("计算式：如 2*(5.4+3.6)[外墙] - 1.5*2.1[扣门] + SIND(30)*2")
                    .text(self.draft.formula.as_str())
                    .on_text_changed(context.callback(msg_edit_formula))
                    .grid_column(0),
                unit_quick.grid_column(1),
            ));

        let edit_row3 = Grid::new()
            .columns([GridLength::Star(1.0), GridLength::Auto])
            .column_spacing(8.0)
            .children((
                TextBox::new()
                    .placeholder_text("备注 / 图集依据 / 审计说明")
                    .text(self.draft.note.as_str())
                    .on_text_changed(context.callback(msg_edit_note))
                    .grid_column(0),
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(6.0)
                    .grid_column(1)
                    .children((
                        Button::new().content("添加新行").on_click(context.message(AppMsg::AddNewRow)),
                        Button::new().content("更新选中行").on_click(context.message(AppMsg::UpdateSelectedRow)),
                        Button::new().content("复制行").on_click(context.message(AppMsg::DuplicateSelectedRow)),
                        Button::new().content("插分部").on_click(context.message(AppMsg::InsertSectionRow)),
                        Button::new().content("上移").on_click(context.message(AppMsg::MoveRowUp)),
                        Button::new().content("下移").on_click(context.message(AppMsg::MoveRowDown)),
                        Button::new().content("删除").on_click(context.message(AppMsg::DeleteSelectedRow)),
                    )),
            ));

        let mut unit_totals: BTreeMap<String, f64> = BTreeMap::new();
        for (row, ev) in self.doc.rows.iter().zip(evals.iter()) {
            if row.kind == RowKind::Normal {
                if let Ok(val) = ev.subtotal {
                    let u = if row.unit.trim().is_empty() {
                        "无单位".to_string()
                    } else {
                        row.unit.trim().to_string()
                    };
                    *unit_totals.entry(u).or_insert(0.0) += val;
                }
            }
        }
        let summary_str = if unit_totals.is_empty() {
            "暂无计算项".to_string()
        } else {
            unit_totals
                .iter()
                .map(|(u, v)| format!("{u}: {v:.3}"))
                .collect::<Vec<_>>()
                .join("  |  ")
        };

        let preview_bar = TextBlock::new().text(self.preview_draft());
        let footer = TextBlock::new().text(format!(
            "当前编辑专业: {}   |   分类汇总 -> {}   |   {}",
            self.draft.specialty.label(),
            summary_str,
            self.status_text
        ));

        let root = Grid::new()
            .rows([
                GridLength::Auto,
                GridLength::Auto,
                GridLength::Auto,
                GridLength::Auto,
                GridLength::Star(1.0),
                GridLength::Auto,
                GridLength::Auto,
            ])
            .row_spacing(8.0)
            .margin(Thickness::new(14.0, 10.0, 14.0, 10.0))
            .children((
                file_bar.grid_row(0),
                spec_selector.grid_row(1),
                template_bar.grid_row(2),
                list_header.grid_row(3),
                list_view.grid_row(4),
                StackPanel::new()
                    .spacing(6.0)
                    .grid_row(5)
                    .children((edit_row1, edit_row2, edit_row3, preview_bar)),
                footer.grid_row(6),
            ));

        context.window_frame("工程算盘 v0.1 - 现代工程量计算书", root)
    }
}

fn main() {
    App::run_component::<GcspApp>(()).unwrap();
}
