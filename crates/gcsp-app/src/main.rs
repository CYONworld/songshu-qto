#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use gcsp_cad::{load_cad_file, render_cad_preview_png, CadDocument};
use gcsp_core::templates::builtin_templates;
use gcsp_core::{evaluate_sheet, formula, CalcRow, CalcSheet, ProjectDoc, RowKind, Specialty};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use windows_reactor::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkspaceTab {
    Sheets,
    Cad,
}

#[derive(Clone)]
enum AppMsg {
    ToggleDarkTheme,
    SwitchTab(WorkspaceTab),

    EditProjectName(String),
    NewProject,
    PickOpenProject,
    ProjectOpened(Result<(PathBuf, ProjectDoc), String>),
    SaveProject,
    PickSaveProject,
    ProjectSaved(Result<PathBuf, String>),
    PickExportXlsx,
    XlsxExported(Result<PathBuf, String>),

    SelectSheet(usize),
    CreateSheet(Specialty),
    DuplicateCurrentSheet,
    DeleteCurrentSheet,
    RenameCurrentSheet(String),

    SelectRow(usize),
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
    InsertTemplateDirectly(usize),

    PickImportCad,
    CadLoaded(Result<CadDocument, String>),
    SetCadUnitMmToM(bool),
    ToggleCadLayer(String),
    CadZoom(f64),
    CadPan(f64, f64),
    CadResetView,
    ImportCadLayerLength(String),
    ImportCadClosedRegion(String, usize, bool),
    ImportCadBlockCount(String, String),
}

fn msg_project_name(s: Rc<str>) -> AppMsg { AppMsg::EditProjectName(s.to_string()) }
fn msg_sheet_name(s: Rc<str>) -> AppMsg { AppMsg::RenameCurrentSheet(s.to_string()) }
fn msg_edit_name(s: Rc<str>) -> AppMsg { AppMsg::EditName(s.to_string()) }
fn msg_edit_var_name(s: Rc<str>) -> AppMsg { AppMsg::EditVarName(s.to_string()) }
fn msg_edit_formula(s: Rc<str>) -> AppMsg { AppMsg::EditFormula(s.to_string()) }
fn msg_edit_count(s: Rc<str>) -> AppMsg { AppMsg::EditCount(s.to_string()) }
fn msg_edit_unit(s: Rc<str>) -> AppMsg { AppMsg::EditUnit(s.to_string()) }
fn msg_edit_note(s: Rc<str>) -> AppMsg { AppMsg::EditNote(s.to_string()) }

struct ThemePalette {
    window_bg: Color,
    sidebar_bg: Color,
    card_bg: Color,
    btn_bg: Color,
    row_even_bg: Color,
    row_odd_bg: Color,
    row_selected_bg: Color,
    section_bg: Color,
    border: Color,
    accent_bg: Color,
    accent_border: Color,
    text_primary: Color,
    text_muted: Color,
    text_accent: Color,
}

impl ThemePalette {
    fn for_mode(is_dark: bool) -> Self {
        if is_dark {
            Self {
                window_bg: Color::argb(255, 22, 25, 31),
                sidebar_bg: Color::argb(255, 29, 33, 41),
                card_bg: Color::argb(255, 36, 41, 51),
                btn_bg: Color::argb(255, 48, 55, 68),
                row_even_bg: Color::argb(255, 33, 38, 47),
                row_odd_bg: Color::argb(255, 39, 45, 56),
                row_selected_bg: Color::argb(255, 26, 61, 98),
                section_bg: Color::argb(255, 43, 52, 68),
                border: Color::argb(255, 58, 66, 82),
                accent_bg: Color::argb(255, 19, 102, 184),
                accent_border: Color::argb(255, 76, 158, 245),
                text_primary: Color::argb(255, 236, 240, 246),
                text_muted: Color::argb(255, 156, 166, 184),
                text_accent: Color::argb(255, 102, 184, 255),
            }
        } else {
            Self {
                window_bg: Color::argb(255, 224, 230, 238),
                sidebar_bg: Color::argb(255, 234, 239, 245),
                card_bg: Color::argb(255, 242, 245, 249),
                btn_bg: Color::argb(255, 228, 234, 242),
                row_even_bg: Color::argb(255, 244, 246, 250),
                row_odd_bg: Color::argb(255, 235, 240, 246),
                row_selected_bg: Color::argb(255, 204, 225, 248),
                section_bg: Color::argb(255, 215, 226, 239),
                border: Color::argb(255, 190, 200, 214),
                accent_bg: Color::argb(255, 15, 108, 189),
                accent_border: Color::argb(255, 15, 108, 189),
                text_primary: Color::argb(255, 28, 34, 43),
                text_muted: Color::argb(255, 86, 98, 115),
                text_accent: Color::argb(255, 10, 88, 168),
            }
        }
    }
}

/// 固定高度卡片：底层 Border 画背景+1px边框，上层 StackPanel 做内边距
fn framed_card(bg: Color, border: Color, pad: Thickness, inner: impl Into<View>) -> Grid {
    Grid::new().children((
        Border::new()
            .background(Brush::Solid(bg))
            .border_brush(Brush::Solid(border))
            .border_thickness(Thickness::uniform(1.0)),
        StackPanel::new().padding(pad).children((inner.into(),)),
    ))
}

/// 自适应高度卡片：底层 Border 画背景+1px边框，上层 Grid 用 margin 保证 Star(1.0)/ScrollViewer 撑满高度
fn framed_stretch(bg: Color, border: Color, pad: Thickness, inner: Grid) -> Grid {
    Grid::new().children((
        Border::new()
            .background(Brush::Solid(bg))
            .border_brush(Brush::Solid(border))
            .border_thickness(Thickness::uniform(1.0)),
        inner.margin(pad),
    ))
}

fn btn_txt(label: &str, color: Color) -> TextBlock {
    TextBlock::new().text(label).foreground(Brush::Solid(color))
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
    is_dark: bool,
    tab: WorkspaceTab,
    doc: ProjectDoc,
    active_sheet_idx: usize,
    selected_row_idx: Option<usize>,
    current_file: Option<PathBuf>,
    draft: DraftRow,
    status_text: String,

    cad_doc: Option<CadDocument>,
    cad_mm_to_m: bool,
    cad_zoom: f64,
    cad_pan_x: f64,
    cad_pan_y: f64,
    cad_preview_path: Option<PathBuf>,
    cad_render_seq: u64,
}

impl GcspApp {
    fn active_sheet(&self) -> &CalcSheet {
        &self.doc.sheets[self.active_sheet_idx.min(self.doc.sheets.len() - 1)]
    }

    fn active_sheet_mut(&mut self) -> &mut CalcSheet {
        let idx = self.active_sheet_idx.min(self.doc.sheets.len() - 1);
        &mut self.doc.sheets[idx]
    }

    fn ensure_nonempty_sheets(&mut self) {
        if self.doc.sheets.is_empty() {
            self.doc.sheets.push(CalcSheet::new_with_starter("工程量计算表1", Specialty::Civil));
            self.active_sheet_idx = 0;
        }
        if self.active_sheet_idx >= self.doc.sheets.len() {
            self.active_sheet_idx = self.doc.sheets.len() - 1;
        }
    }

    fn load_row_into_draft(&mut self, row_idx: usize) {
        if let Some(row) = self.active_sheet().rows.get(row_idx).cloned() {
            self.draft = DraftRow {
                specialty: row.specialty,
                var_name: row.var_name,
                name: row.name,
                formula: row.formula,
                count_expr: row.count_expr,
                unit: row.unit,
                note: row.note,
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
            return "提示: 支持 [注释]、5%、SIND(30)、PRISMOID(...)、PIPE_INSU(...)、R1/变量引用".into();
        }
        let mut temp_sheet = self.active_sheet().clone();
        let draft_row = self.build_row_from_draft();
        let target_idx = if let Some(idx) = self.selected_row_idx.filter(|&i| i < temp_sheet.rows.len()) {
            temp_sheet.rows[idx] = draft_row;
            idx
        } else {
            temp_sheet.rows.push(draft_row);
            temp_sheet.rows.len() - 1
        };
        let evals = evaluate_sheet(&temp_sheet, self.doc.expr_decimals, self.doc.total_decimals);
        if let Some(ev) = evals.get(target_idx) {
            match (&ev.expr_value, &ev.subtotal) {
                (Ok(expr_v), Ok(sub_v)) => {
                    format!("去注释式: {cleaned}   |   单件 = {expr_v:.4}   小计 = {sub_v:.3} {}", self.draft.unit)
                }
                (Err(e), _) => format!("公式错误: {e}"),
                (_, Err(e)) => format!("计算错误: {e}"),
            }
        } else {
            String::new()
        }
    }

    fn rerender_cad_preview(&mut self) {
        let Some(ref cad) = self.cad_doc else { return };
        if let Some(old) = self.cad_preview_path.take() {
            let _ = std::fs::remove_file(old);
        }
        self.cad_render_seq += 1;
        let cache_dir = std::env::temp_dir().join("gcsp_cad_cache");
        let _ = std::fs::create_dir_all(&cache_dir);
        let out_png = cache_dir.join(format!("cad_preview_{}.png", self.cad_render_seq));
        if let Err(e) = render_cad_preview_png(cad, &out_png, 920, 560, self.cad_zoom, self.cad_pan_x, self.cad_pan_y) {
            self.status_text = e;
        } else {
            self.cad_preview_path = Some(out_png);
        }
    }

    fn cad_scale_len(&self) -> f64 {
        if self.cad_mm_to_m { 0.001 } else { 1.0 }
    }
}

impl Component for GcspApp {
    type Input = ();
    type Message = AppMsg;

    fn create(_input: &(), _context: &ComponentContext<Self>) -> Self {
        let mut app = Self {
            is_dark: true,
            tab: WorkspaceTab::Sheets,
            doc: ProjectDoc::default(),
            active_sheet_idx: 0,
            selected_row_idx: Some(1),
            current_file: None,
            draft: DraftRow::default(),
            status_text: "就绪 - 护眼深色模式（支持新建多计算表 & 导入 DWG/DXF 图纸）".into(),
            cad_doc: None,
            cad_mm_to_m: true,
            cad_zoom: 1.0,
            cad_pan_x: 0.0,
            cad_pan_y: 0.0,
            cad_preview_path: None,
            cad_render_seq: 0,
        };
        app.load_row_into_draft(1);
        app
    }

    fn update(&mut self, message: AppMsg, context: &ComponentContext<Self>) {
        match message {
            AppMsg::ToggleDarkTheme => { self.is_dark = !self.is_dark; }
            AppMsg::SwitchTab(t) => { self.tab = t; }
            AppMsg::EditProjectName(s) => { self.doc.project_name = s; }
            AppMsg::NewProject => {
                self.doc = ProjectDoc {
                    project_name: "新建工程项目".into(),
                    expr_decimals: 4,
                    total_decimals: 3,
                    sheets: vec![CalcSheet::new_with_starter("1#楼-土建计算表", Specialty::Civil)],
                };
                self.active_sheet_idx = 0;
                self.selected_row_idx = Some(0);
                self.current_file = None;
                self.load_row_into_draft(0);
                self.tab = WorkspaceTab::Sheets;
                self.status_text = "已新建空白工程（可在左侧继续新建多张表）".into();
            }
            AppMsg::PickOpenProject => {
                context.spawn_background(|_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("打开工程算盘文件")
                        .add_filter("工程算盘文件", &["gcsp", "json"])
                        .pick_file();
                    match picked {
                        Some(path) => match std::fs::read_to_string(&path) {
                            Ok(txt) => match ProjectDoc::from_json_str(&txt) {
                                Ok(doc) => AppMsg::ProjectOpened(Ok((path, doc))),
                                Err(e) => AppMsg::ProjectOpened(Err(e)),
                            },
                            Err(e) => AppMsg::ProjectOpened(Err(format!("读取失败: {e}"))),
                        },
                        None => AppMsg::ProjectOpened(Err("已取消打开".into())),
                    }
                });
            }
            AppMsg::ProjectOpened(Ok((path, doc))) => {
                self.doc = doc;
                self.ensure_nonempty_sheets();
                self.active_sheet_idx = 0;
                self.selected_row_idx = if self.active_sheet().rows.is_empty() { None } else { Some(0) };
                if let Some(i) = self.selected_row_idx { self.load_row_into_draft(i); }
                self.current_file = Some(path.clone());
                self.tab = WorkspaceTab::Sheets;
                self.status_text = format!("已打开工程: {}", path.display());
            }
            AppMsg::ProjectOpened(Err(e)) => self.status_text = e,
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
                let default_fn = format!("{}.gcsp", self.doc.project_name);
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("保存工程算盘文件")
                        .add_filter("工程算盘文件", &["gcsp"])
                        .set_file_name(&default_fn)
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
            AppMsg::ProjectSaved(Err(e)) => self.status_text = e,
            AppMsg::PickExportXlsx => {
                let doc_clone = self.doc.clone();
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导出多表带公式 Excel 计算书")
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
                self.status_text = format!("Excel 已导出(含总汇总+各分表真公式): {}", path.display());
            }
            AppMsg::XlsxExported(Err(e)) => self.status_text = e,

            AppMsg::SelectSheet(idx) => {
                if idx < self.doc.sheets.len() {
                    self.active_sheet_idx = idx;
                    self.selected_row_idx = if self.active_sheet().rows.is_empty() { None } else { Some(0) };
                    if let Some(r) = self.selected_row_idx {
                        self.load_row_into_draft(r);
                    } else {
                        self.draft = DraftRow { specialty: self.active_sheet().default_specialty, ..Default::default() };
                    }
                    self.tab = WorkspaceTab::Sheets;
                    self.status_text = format!("已切换到计算表【{}】", self.active_sheet().sheet_name);
                }
            }
            AppMsg::CreateSheet(spec) => {
                let n = self.doc.sheets.len() + 1;
                let title = format!("计算表{n}-{}", spec.label());
                self.doc.sheets.push(CalcSheet::new_with_starter(title.clone(), spec));
                self.active_sheet_idx = self.doc.sheets.len() - 1;
                self.selected_row_idx = Some(0);
                self.load_row_into_draft(0);
                self.tab = WorkspaceTab::Sheets;
                self.status_text = format!("已新建【{title}】，并自带起始算量行");
            }
            AppMsg::DuplicateCurrentSheet => {
                let mut copy = self.active_sheet().clone();
                copy.sheet_name = format!("{}(副本)", copy.sheet_name);
                self.doc.sheets.push(copy);
                self.active_sheet_idx = self.doc.sheets.len() - 1;
                self.status_text = "已复制当前计算表".into();
            }
            AppMsg::DeleteCurrentSheet => {
                if self.doc.sheets.len() <= 1 {
                    self.status_text = "至少保留 1 张计算表".into();
                    return;
                }
                self.doc.sheets.remove(self.active_sheet_idx);
                self.ensure_nonempty_sheets();
                self.selected_row_idx = if self.active_sheet().rows.is_empty() { None } else { Some(0) };
                if let Some(r) = self.selected_row_idx { self.load_row_into_draft(r); }
                self.status_text = "已删除计算表".into();
            }
            AppMsg::RenameCurrentSheet(s) => { self.active_sheet_mut().sheet_name = s; }

            AppMsg::SelectRow(idx) => {
                if idx < self.active_sheet().rows.len() {
                    self.selected_row_idx = Some(idx);
                    self.load_row_into_draft(idx);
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
                self.active_sheet_mut().rows.push(row);
                let new_idx = self.active_sheet().rows.len() - 1;
                self.selected_row_idx = Some(new_idx);
                self.draft.var_name.clear();
                self.draft.name.clear();
                self.draft.formula.clear();
                self.draft.count_expr = "1".into();
                self.draft.note.clear();
                self.status_text = format!("已添加新算量行（当前表共 {} 行）", self.active_sheet().rows.len());
            }
            AppMsg::UpdateSelectedRow => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.active_sheet().rows.len()) {
                    let existing_kind = self.active_sheet().rows[idx].kind;
                    let mut updated = self.build_row_from_draft();
                    updated.kind = existing_kind;
                    self.active_sheet_mut().rows[idx] = updated;
                    self.status_text = format!("已更新第 {} 行", idx + 1);
                } else {
                    self.status_text = "请先点击列表行左侧“选”按钮选中一行再更新".into();
                }
            }
            AppMsg::DuplicateSelectedRow => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.active_sheet().rows.len()) {
                    let mut copy = self.active_sheet().rows[idx].clone();
                    copy.var_name.clear();
                    self.active_sheet_mut().rows.insert(idx + 1, copy);
                    self.selected_row_idx = Some(idx + 1);
                    self.load_row_into_draft(idx + 1);
                    self.status_text = "已复制选中行到下方".into();
                }
            }
            AppMsg::InsertSectionRow => {
                let title = if self.draft.name.trim().is_empty() {
                    "新分部工程".to_string()
                } else {
                    self.draft.name.trim().to_string()
                };
                let sec = CalcRow::new_section(self.draft.specialty, title);
                let insert_at = self.selected_row_idx.map(|i| (i + 1).min(self.active_sheet().rows.len()))
                    .unwrap_or_else(|| self.active_sheet().rows.len());
                self.active_sheet_mut().rows.insert(insert_at, sec);
                self.selected_row_idx = Some(insert_at);
                self.status_text = "已插入分部标题行".into();
            }
            AppMsg::MoveRowUp => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i > 0 && i < self.active_sheet().rows.len()) {
                    self.active_sheet_mut().rows.swap(idx, idx - 1);
                    self.selected_row_idx = Some(idx - 1);
                    self.load_row_into_draft(idx - 1);
                    self.status_text = "已上移".into();
                }
            }
            AppMsg::MoveRowDown => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i + 1 < self.active_sheet().rows.len()) {
                    self.active_sheet_mut().rows.swap(idx, idx + 1);
                    self.selected_row_idx = Some(idx + 1);
                    self.load_row_into_draft(idx + 1);
                    self.status_text = "已下移".into();
                }
            }
            AppMsg::DeleteSelectedRow => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.active_sheet().rows.len()) {
                    self.active_sheet_mut().rows.remove(idx);
                    let len = self.active_sheet().rows.len();
                    self.selected_row_idx = if len == 0 { None } else { Some(idx.min(len - 1)) };
                    if let Some(new_i) = self.selected_row_idx { self.load_row_into_draft(new_i); }
                    self.status_text = "已删除选中行".into();
                }
            }
            AppMsg::InsertTemplateDirectly(tpl_idx) => {
                let tpls = builtin_templates();
                if let Some(t) = tpls.get(tpl_idx) {
                    let row = CalcRow {
                        kind: RowKind::Normal,
                        specialty: t.specialty,
                        var_name: String::new(),
                        name: t.default_name.into(),
                        formula: t.formula.into(),
                        count_expr: t.count_expr.into(),
                        unit: t.unit.into(),
                        note: t.note.into(),
                    };
                    self.active_sheet_mut().rows.push(row);
                    let new_idx = self.active_sheet().rows.len() - 1;
                    self.selected_row_idx = Some(new_idx);
                    self.load_row_into_draft(new_idx);
                    self.status_text = format!("已将模板【{}】直接插入表格！下方修改尺寸后点“更新选中行”", t.title);
                }
            }

            AppMsg::PickImportCad => {
                self.status_text = "正在选择 CAD 图纸（支持 .dwg / .dxf，DWG将自动调本机AutoCAD/ODA转换）...".into();
                context.spawn_background(|_| {
                    let picked = rfd::FileDialog::new()
                        .set_title("导入 AutoCAD / 天正图纸 (.dwg / .dxf)")
                        .add_filter("CAD 图纸", &["dwg", "dxf"])
                        .pick_file();
                    match picked {
                        Some(path) => AppMsg::CadLoaded(load_cad_file(&path)),
                        None => AppMsg::CadLoaded(Err("已取消导入图纸".into())),
                    }
                });
            }
            AppMsg::CadLoaded(Ok(cad)) => {
                let note = cad.note.clone();
                let layer_cnt = cad.layers.len();
                let prim_cnt = cad.primitives.len();
                self.cad_doc = Some(cad);
                self.cad_zoom = 1.0;
                self.cad_pan_x = 0.0;
                self.cad_pan_y = 0.0;
                self.tab = WorkspaceTab::Cad;
                self.rerender_cad_preview();
                self.status_text = format!("{note} | 共 {layer_cnt} 个图层, {prim_cnt} 个几何图元");
            }
            AppMsg::CadLoaded(Err(e)) => { self.status_text = e; }
            AppMsg::SetCadUnitMmToM(mm_to_m) => {
                self.cad_mm_to_m = mm_to_m;
                self.status_text = if mm_to_m { "CAD单位已设为 mm→m".into() } else { "CAD单位已设为 m".into() };
            }
            AppMsg::ToggleCadLayer(layer_name) => {
                if let Some(ref mut cad) = self.cad_doc {
                    if let Some(l) = cad.layers.get_mut(&layer_name) { l.visible = !l.visible; }
                }
                self.rerender_cad_preview();
            }
            AppMsg::CadZoom(factor) => {
                self.cad_zoom = (self.cad_zoom * factor).clamp(0.25, 20.0);
                self.rerender_cad_preview();
            }
            AppMsg::CadPan(dx, dy) => {
                self.cad_pan_x += dx / self.cad_zoom;
                self.cad_pan_y += dy / self.cad_zoom;
                self.rerender_cad_preview();
            }
            AppMsg::CadResetView => {
                self.cad_zoom = 1.0; self.cad_pan_x = 0.0; self.cad_pan_y = 0.0;
                self.rerender_cad_preview();
            }
            AppMsg::ImportCadLayerLength(layer_name) => {
                let scale = self.cad_scale_len();
                let info = self.cad_doc.as_ref().and_then(|c| c.layers.get(&layer_name))
                    .map(|l| (l.total_length_raw * scale, l.entity_count));
                if let Some((len_m, cnt)) = info {
                    let spec = self.active_sheet().default_specialty;
                    self.active_sheet_mut().rows.push(CalcRow {
                        kind: RowKind::Normal, specialty: spec, var_name: String::new(),
                        name: format!("CAD图层[{layer_name}]线长"),
                        formula: format!("{len_m:.3}[图层{layer_name}共{cnt}根线]"),
                        count_expr: "1".into(), unit: "m".into(), note: "CAD图纸提取".into(),
                    });
                    let idx = self.active_sheet().rows.len() - 1;
                    self.selected_row_idx = Some(idx);
                    self.load_row_into_draft(idx);
                    self.status_text = format!("已提取图层 [{layer_name}] 长度 {len_m:.3} m 到当前算量表！");
                }
            }
            AppMsg::ImportCadClosedRegion(layer_name, reg_idx, deco_combo) => {
                let scale = self.cad_scale_len();
                let reg = self.cad_doc.as_ref().and_then(|c| c.layers.get(&layer_name))
                    .and_then(|l| l.closed_regions.get(reg_idx))
                    .map(|r| (r.area_raw * scale * scale, r.perimeter_raw * scale));
                if let Some((area_m2, peri_m)) = reg {
                    if deco_combo {
                        let base_n = self.active_sheet().rows.len() + 1;
                        self.active_sheet_mut().rows.push(CalcRow {
                            kind: RowKind::Normal, specialty: Specialty::Decoration, var_name: format!("S{base_n}"),
                            name: format!("房间地面({layer_name}#{})", reg_idx + 1),
                            formula: format!("{area_m2:.3}[CAD闭合轮廓面积]"),
                            count_expr: "1".into(), unit: "m²".into(), note: "CAD房间一拖三".into(),
                        });
                        self.active_sheet_mut().rows.push(CalcRow {
                            kind: RowKind::Normal, specialty: Specialty::Decoration, var_name: format!("P{base_n}"),
                            name: format!("房间踢脚线({layer_name}#{})", reg_idx + 1),
                            formula: format!("{peri_m:.3}[CAD闭合周长] - 0.9[扣门宽]"),
                            count_expr: "0.15[150高踢脚]".into(), unit: "m²".into(), note: "可改门宽/高度".into(),
                        });
                        self.active_sheet_mut().rows.push(CalcRow {
                            kind: RowKind::Normal, specialty: Specialty::Decoration, var_name: String::new(),
                            name: format!("房间墙面涂料({layer_name}#{})", reg_idx + 1),
                            formula: format!("{peri_m:.3}[周长]*2.8[净高] - 0.9*2.1[门] - 1.8*1.5[窗]"),
                            count_expr: "1".into(), unit: "m²".into(), note: "按CAD周长自动生成".into(),
                        });
                        self.status_text = format!("已一键生成房间地面({area_m2:.2}m²)+踢脚线+墙面！");
                    } else {
                        let spec = self.active_sheet().default_specialty;
                        self.active_sheet_mut().rows.push(CalcRow {
                            kind: RowKind::Normal, specialty: spec, var_name: String::new(),
                            name: format!("闭合面积({layer_name}#{})", reg_idx + 1),
                            formula: format!("{area_m2:.3}[CAD闭合面积,周长{peri_m:.2}m]"),
                            count_expr: "1".into(), unit: "m²".into(), note: "CAD闭合轮廓提取".into(),
                        });
                        self.status_text = format!("已提取闭合面积 {area_m2:.3} m² 到当前算量表！");
                    }
                }
            }
            AppMsg::ImportCadBlockCount(layer_name, block_name) => {
                let cnt = self.cad_doc.as_ref().and_then(|c| c.layers.get(&layer_name))
                    .and_then(|l| l.block_counts.get(&block_name)).copied();
                if let Some(n) = cnt {
                    let spec = self.active_sheet().default_specialty;
                    self.active_sheet_mut().rows.push(CalcRow {
                        kind: RowKind::Normal, specialty: spec, var_name: String::new(),
                        name: format!("图块[{block_name}]"),
                        formula: format!("{n}[图层{layer_name}自动计数]"),
                        count_expr: "1".into(), unit: "个".into(), note: "CAD图块统计".into(),
                    });
                    self.status_text = format!("已提取图块 [{block_name}] 数量 {n} 个！");
                }
            }
        }
    }

    fn view(&self, _input: &(), context: &mut ViewContext<Self>) -> View {
        let pal = ThemePalette::for_mode(self.is_dark);
        let fg_pri = Brush::Solid(pal.text_primary);
        let fg_mut = Brush::Solid(pal.text_muted);
        let fg_acc = Brush::Solid(pal.text_accent);
        let white = Color::argb(255, 255, 255, 255);

        let top_bar = framed_card(
            pal.card_bg,
            pal.border,
            Thickness::new(10.0, 8.0, 10.0, 8.0),
            Grid::new()
                .columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
                .column_spacing(10.0)
                .children((
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).grid_column(0).children((
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("新建工程", pal.text_primary)).on_click(context.message(AppMsg::NewProject)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("打开(.gcsp)", pal.text_primary)).on_click(context.message(AppMsg::PickOpenProject)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("保存", pal.text_primary)).on_click(context.message(AppMsg::SaveProject)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("另存为", pal.text_primary)).on_click(context.message(AppMsg::PickSaveProject)),
                        Button::new().background(Brush::Solid(pal.accent_bg)).content(btn_txt("导出真公式 Excel", white)).on_click(context.message(AppMsg::PickExportXlsx)),
                    )),
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).grid_column(1).children((
                        Button::new()
                            .background(Brush::Solid(if self.tab == WorkspaceTab::Sheets { pal.accent_bg } else { pal.btn_bg }))
                            .content(btn_txt("算量表格工作区", if self.tab == WorkspaceTab::Sheets { white } else { pal.text_primary }))
                            .on_click(context.message(AppMsg::SwitchTab(WorkspaceTab::Sheets))),
                        Button::new()
                            .background(Brush::Solid(if self.tab == WorkspaceTab::Cad { pal.accent_bg } else { pal.btn_bg }))
                            .content(btn_txt("CAD DWG/DXF 取量", if self.tab == WorkspaceTab::Cad { white } else { pal.text_primary }))
                            .on_click(context.message(AppMsg::SwitchTab(WorkspaceTab::Cad))),
                        Button::new()
                            .background(Brush::Solid(pal.btn_bg))
                            .content(btn_txt("导入 DWG/DXF", pal.text_primary))
                            .on_click(context.message(AppMsg::PickImportCad)),
                    )),
                    Button::new()
                        .background(Brush::Solid(pal.btn_bg))
                        .content(btn_txt(if self.is_dark { "切柔和浅色" } else { "切护眼深色" }, pal.text_primary))
                        .on_click(context.message(AppMsg::ToggleDarkTheme))
                        .grid_column(2),
                )),
        )
        .grid_row(0);

        let sheet_cards: Vec<View> = self
            .doc
            .sheets
            .iter()
            .enumerate()
            .map(|(idx, sh)| {
                let is_sel = idx == self.active_sheet_idx;
                let normal_cnt = sh.rows.iter().filter(|r| r.kind == RowKind::Normal).count();
                framed_card(
                    if is_sel { pal.row_selected_bg } else { pal.card_bg },
                    if is_sel { pal.accent_border } else { pal.border },
                    Thickness::new(8.0, 6.0, 8.0, 6.0),
                    Grid::new()
                        .columns([GridLength::Star(1.0), GridLength::Auto])
                        .column_spacing(6.0)
                        .children((
                            StackPanel::new().spacing(2.0).grid_column(0).children((
                                TextBlock::new().text(sh.sheet_name.as_str()).foreground(fg_pri.clone()).font_size(13.5),
                                TextBlock::new()
                                    .text(format!("{} · {} 项", sh.default_specialty.label(), normal_cnt))
                                    .foreground(fg_mut.clone())
                                    .font_size(11.5),
                            )),
                            Button::new()
                                .background(Brush::Solid(if is_sel { pal.accent_bg } else { pal.btn_bg }))
                                .content(btn_txt(if is_sel { "当前" } else { "打开" }, if is_sel { white } else { pal.text_primary }))
                                .on_click(context.message(AppMsg::SelectSheet(idx)))
                                .grid_column(1),
                        )),
                )
                .into()
            })
            .collect();

        let sidebar = framed_stretch(
            pal.sidebar_bg,
            pal.border,
            Thickness::uniform(10.0),
            Grid::new()
                .rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
                .row_spacing(8.0)
                .children((
                    StackPanel::new().spacing(4.0).grid_row(0).children((
                        TextBlock::new().text("工程项目名称").foreground(fg_mut.clone()).font_size(12.0),
                        TextBox::new().text(self.doc.project_name.as_str()).on_text_changed(context.callback(msg_project_name)),
                    )),
                    StackPanel::new().spacing(4.0).grid_row(1).children((
                        TextBlock::new().text("新建工程量计算表").foreground(fg_mut.clone()).font_size(12.0),
                        StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+土建", pal.text_primary)).on_click(context.message(AppMsg::CreateSheet(Specialty::Civil))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+安装", pal.text_primary)).on_click(context.message(AppMsg::CreateSheet(Specialty::Mep))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+装修", pal.text_primary)).on_click(context.message(AppMsg::CreateSheet(Specialty::Decoration))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+钢筋", pal.text_primary)).on_click(context.message(AppMsg::CreateSheet(Specialty::Rebar))),
                        )),
                    )),
                    ScrollViewer::new().grid_row(2).content(StackPanel::new().spacing(6.0).children(sheet_cards)),
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).grid_row(3).children((
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("复制当前表", pal.text_primary)).on_click(context.message(AppMsg::DuplicateCurrentSheet)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("删除当前表", pal.text_primary)).on_click(context.message(AppMsg::DeleteCurrentSheet)),
                    )),
                )),
        )
        .grid_column(0);

        let main_workspace_grid: Grid = match self.tab {
            WorkspaceTab::Sheets => {
                let active_sheet = self.active_sheet();
                let evals = evaluate_sheet(active_sheet, self.doc.expr_decimals, self.doc.total_decimals);

                let sheet_meta_bar = framed_card(
                    pal.card_bg,
                    pal.border,
                    Thickness::new(10.0, 6.0, 10.0, 6.0),
                    Grid::new()
                        .columns([GridLength::Auto, GridLength::Pixel(200.0), GridLength::Star(1.0)])
                        .column_spacing(8.0)
                        .children((
                            TextBlock::new().text("表名:").foreground(fg_mut.clone()).grid_column(0),
                            TextBox::new().text(active_sheet.sheet_name.as_str()).on_text_changed(context.callback(msg_sheet_name)).grid_column(1),
                            ScrollViewer::new()
                                .horizontal_scroll_bar_visibility(ScrollBarVisibility::Auto)
                                .vertical_scroll_bar_visibility(ScrollBarVisibility::Disabled)
                                .grid_column(2)
                                .content(
                                    StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children(
                                        builtin_templates().iter().enumerate().map(|(i, t)| {
                                            Button::new()
                                                .background(Brush::Solid(pal.btn_bg))
                                                .content(btn_txt(&format!("+ {}", t.title), pal.text_primary))
                                                .on_click(context.message(AppMsg::InsertTemplateDirectly(i)))
                                                .into()
                                        }).collect::<Vec<View>>(),
                                    ),
                                ),
                        )),
                )
                .grid_row(0);

                let list_header = framed_card(
                    pal.section_bg,
                    pal.border,
                    Thickness::new(10.0, 7.0, 10.0, 7.0),
                    Grid::new()
                        .columns([
                            GridLength::Pixel(54.0), GridLength::Pixel(48.0), GridLength::Pixel(70.0),
                            GridLength::Pixel(74.0), GridLength::Pixel(165.0), GridLength::Star(1.0),
                            GridLength::Pixel(92.0), GridLength::Pixel(125.0),
                        ])
                        .children((
                            TextBlock::new().text("操作").foreground(fg_acc.clone()).grid_column(0),
                            TextBlock::new().text("序号").foreground(fg_acc.clone()).grid_column(1),
                            TextBlock::new().text("专业").foreground(fg_acc.clone()).grid_column(2),
                            TextBlock::new().text("变量").foreground(fg_acc.clone()).grid_column(3),
                            TextBlock::new().text("构件 / 项目名称").foreground(fg_acc.clone()).grid_column(4),
                            TextBlock::new().text("计算式（支持 [注释] 与引用）").foreground(fg_acc.clone()).grid_column(5),
                            TextBlock::new().text("数量/系数").foreground(fg_acc.clone()).grid_column(6),
                            TextBlock::new().text("工程量小计").foreground(fg_acc.clone()).grid_column(7),
                        )),
                )
                .grid_row(1);

                let row_views: Vec<View> = if active_sheet.rows.is_empty() {
                    vec![framed_card(
                        pal.card_bg,
                        pal.border,
                        Thickness::new(20.0, 24.0, 20.0, 24.0),
                        TextBlock::new()
                            .text("当前表暂无算量行：可点击上方“+ 模板”直接插入，或在下方输入名称与计算式后点“添加新行”")
                            .foreground(fg_mut.clone()),
                    ).into()]
                } else {
                    active_sheet.rows.iter().zip(evals.iter()).enumerate().map(|(idx, (row, ev))| {
                        let is_sel = self.selected_row_idx == Some(idx);
                        let bg = if is_sel { pal.row_selected_bg } else if row.kind == RowKind::Section { pal.section_bg } else if idx % 2 == 0 { pal.row_even_bg } else { pal.row_odd_bg };
                        let bd = if is_sel { pal.accent_border } else { pal.border };

                        let sel_btn = Button::new()
                            .background(Brush::Solid(if is_sel { pal.accent_bg } else { pal.btn_bg }))
                            .content(btn_txt(if is_sel { "✓" } else { "选" }, if is_sel { white } else { pal.text_primary }))
                            .on_click(context.message(AppMsg::SelectRow(idx)));

                        let inner: View = if row.kind == RowKind::Section {
                            Grid::new().columns([GridLength::Pixel(54.0), GridLength::Star(1.0)]).children((
                                sel_btn.grid_column(0),
                                TextBlock::new().text(format!("▎ {}   [{}]", row.name, row.specialty.label())).foreground(fg_acc.clone()).font_size(14.0).grid_column(1),
                            )).into()
                        } else {
                            let sub_str = match &ev.subtotal {
                                Ok(v) => format!("{v:.3} {}", row.unit),
                                Err(_) => "公式有误!".into(),
                            };
                            Grid::new()
                                .columns([
                                    GridLength::Pixel(54.0), GridLength::Pixel(48.0), GridLength::Pixel(70.0),
                                    GridLength::Pixel(74.0), GridLength::Pixel(165.0), GridLength::Star(1.0),
                                    GridLength::Pixel(92.0), GridLength::Pixel(125.0),
                                ])
                                .children((
                                    sel_btn.grid_column(0),
                                    TextBlock::new().text(format!("R{}", ev.seq_label)).foreground(fg_mut.clone()).grid_column(1),
                                    TextBlock::new().text(row.specialty.label()).foreground(fg_mut.clone()).grid_column(2),
                                    TextBlock::new().text(row.var_name.as_str()).foreground(fg_acc.clone()).grid_column(3),
                                    TextBlock::new().text(row.name.as_str()).foreground(fg_pri.clone()).grid_column(4),
                                    TextBlock::new().text(row.formula.as_str()).foreground(fg_pri.clone()).grid_column(5),
                                    TextBlock::new().text(row.count_expr.as_str()).foreground(fg_mut.clone()).grid_column(6),
                                    TextBlock::new().text(sub_str).foreground(fg_acc.clone()).grid_column(7),
                                ))
                                .into()
                        };
                        framed_card(bg, bd, Thickness::new(8.0, 5.0, 8.0, 5.0), inner).into()
                    }).collect()
                };

                let table_scroll = framed_stretch(
                    pal.sidebar_bg,
                    pal.border,
                    Thickness::uniform(4.0),
                    Grid::new().children((ScrollViewer::new().content(StackPanel::new().spacing(3.0).children(row_views)),)),
                )
                .grid_row(2);

                let spec_btns = StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("土建", pal.text_primary)).on_click(context.message(AppMsg::SetEditSpecialty(Specialty::Civil))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("安装", pal.text_primary)).on_click(context.message(AppMsg::SetEditSpecialty(Specialty::Mep))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("装修", pal.text_primary)).on_click(context.message(AppMsg::SetEditSpecialty(Specialty::Decoration))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("钢筋", pal.text_primary)).on_click(context.message(AppMsg::SetEditSpecialty(Specialty::Rebar))),
                ));

                let edit_row1 = Grid::new()
                    .columns([GridLength::Star(2.0), GridLength::Pixel(115.0), GridLength::Auto, GridLength::Pixel(130.0), GridLength::Pixel(75.0)])
                    .column_spacing(8.0)
                    .children((
                        TextBox::new().placeholder_text("构件/项目名称（如：一层外墙砌筑）").text(self.draft.name.as_str()).on_text_changed(context.callback(msg_edit_name)).grid_column(0),
                        TextBox::new().placeholder_text("变量名(可选)").text(self.draft.var_name.as_str()).on_text_changed(context.callback(msg_edit_var_name)).grid_column(1),
                        spec_btns.grid_column(2),
                        TextBox::new().placeholder_text("数量/系数").text(self.draft.count_expr.as_str()).on_text_changed(context.callback(msg_edit_count)).grid_column(3),
                        TextBox::new().placeholder_text("单位").text(self.draft.unit.as_str()).on_text_changed(context.callback(msg_edit_unit)).grid_column(4),
                    ));

                let unit_quick = StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("m²", pal.text_primary)).on_click(context.message(AppMsg::SetEditUnitQuick("m²"))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("m³", pal.text_primary)).on_click(context.message(AppMsg::SetEditUnitQuick("m³"))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("m", pal.text_primary)).on_click(context.message(AppMsg::SetEditUnitQuick("m"))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("kg", pal.text_primary)).on_click(context.message(AppMsg::SetEditUnitQuick("kg"))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("t", pal.text_primary)).on_click(context.message(AppMsg::SetEditUnitQuick("t"))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("个", pal.text_primary)).on_click(context.message(AppMsg::SetEditUnitQuick("个"))),
                ));

                let edit_row2 = Grid::new().columns([GridLength::Star(1.0), GridLength::Auto]).column_spacing(8.0).children((
                    TextBox::new().placeholder_text("计算式：如 2*(5.4+3.6)[外墙] - 1.5*2.1[扣门] + SIND(30)*2").text(self.draft.formula.as_str()).on_text_changed(context.callback(msg_edit_formula)).grid_column(0),
                    unit_quick.grid_column(1),
                ));

                let edit_row3 = Grid::new().columns([GridLength::Star(1.0), GridLength::Auto]).column_spacing(8.0).children((
                    TextBox::new().placeholder_text("备注 / 图集依据 / 审计说明").text(self.draft.note.as_str()).on_text_changed(context.callback(msg_edit_note)).grid_column(0),
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).grid_column(1).children((
                        Button::new().background(Brush::Solid(pal.accent_bg)).content(btn_txt("添加新行", white)).on_click(context.message(AppMsg::AddNewRow)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("更新选中行", pal.text_primary)).on_click(context.message(AppMsg::UpdateSelectedRow)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("复制行", pal.text_primary)).on_click(context.message(AppMsg::DuplicateSelectedRow)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("插分部", pal.text_primary)).on_click(context.message(AppMsg::InsertSectionRow)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("上移", pal.text_primary)).on_click(context.message(AppMsg::MoveRowUp)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("下移", pal.text_primary)).on_click(context.message(AppMsg::MoveRowDown)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("删除", pal.text_primary)).on_click(context.message(AppMsg::DeleteSelectedRow)),
                    )),
                ));

                let edit_card = framed_card(
                    pal.card_bg,
                    pal.border,
                    Thickness::new(10.0, 8.0, 10.0, 8.0),
                    StackPanel::new().spacing(6.0).children((
                        edit_row1, edit_row2, edit_row3,
                        TextBlock::new().text(self.preview_draft()).foreground(fg_acc.clone()),
                    )),
                )
                .grid_row(3);

                Grid::new()
                    .rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
                    .row_spacing(6.0)
                    .children((sheet_meta_bar, list_header, table_scroll, edit_card))
            }

            WorkspaceTab::Cad => {
                if let Some(ref cad) = self.cad_doc {
                    let scale = self.cad_scale_len();
                    let cad_toolbar = framed_card(
                        pal.card_bg,
                        pal.border,
                        Thickness::new(8.0, 6.0, 8.0, 6.0),
                        StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("放大+", pal.text_primary)).on_click(context.message(AppMsg::CadZoom(1.35))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("缩小-", pal.text_primary)).on_click(context.message(AppMsg::CadZoom(0.74))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("全图", pal.text_primary)).on_click(context.message(AppMsg::CadResetView)),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("←", pal.text_primary)).on_click(context.message(AppMsg::CadPan(-0.18, 0.0))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("→", pal.text_primary)).on_click(context.message(AppMsg::CadPan(0.18, 0.0))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("↑", pal.text_primary)).on_click(context.message(AppMsg::CadPan(0.0, 0.18))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("↓", pal.text_primary)).on_click(context.message(AppMsg::CadPan(0.0, -0.18))),
                            Button::new()
                                .background(Brush::Solid(if self.cad_mm_to_m { pal.accent_bg } else { pal.btn_bg }))
                                .content(btn_txt("单位: mm→m", if self.cad_mm_to_m { white } else { pal.text_primary }))
                                .on_click(context.message(AppMsg::SetCadUnitMmToM(true))),
                            Button::new()
                                .background(Brush::Solid(if !self.cad_mm_to_m { pal.accent_bg } else { pal.btn_bg }))
                                .content(btn_txt("单位: m", if !self.cad_mm_to_m { white } else { pal.text_primary }))
                                .on_click(context.message(AppMsg::SetCadUnitMmToM(false))),
                        )),
                    )
                    .grid_row(0);

                    let preview_view: View = if let Some(ref png) = self.cad_preview_path {
                        let uri = format!("file:///{}", png.to_string_lossy().replace('\\', "/"));
                        match Image::new().source(uri.as_str()) {
                            Ok(img) => img.into(),
                            Err(_) => TextBlock::new().text("预览图加载失败").foreground(fg_mut.clone()).into(),
                        }
                    } else {
                        TextBlock::new().text("正在渲染图纸预览...").foreground(fg_mut.clone()).into()
                    };

                    let canvas_box = framed_stretch(
                        Color::argb(255, 24, 28, 36),
                        pal.border,
                        Thickness::uniform(4.0),
                        Grid::new().children((preview_view,)),
                    )
                    .grid_column(0);

                    let mut extract_items: Vec<View> = Vec::new();
                    for (lname, stat) in &cad.layers {
                        let len_m = stat.total_length_raw * scale;
                        let vis_txt = if stat.visible { "显" } else { "隐" };
                        let mut layer_children: Vec<View> = vec![
                            Grid::new().columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto]).column_spacing(6.0).children((
                                Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt(vis_txt, pal.text_primary)).on_click(context.message(AppMsg::ToggleCadLayer(lname.clone()))).grid_column(0),
                                TextBlock::new().text(format!("[{lname}] ({}图元) 总长 {len_m:.2}m", stat.entity_count)).foreground(fg_pri.clone()).grid_column(1),
                                Button::new().background(Brush::Solid(pal.accent_bg)).content(btn_txt("+入表(长)", white)).on_click(context.message(AppMsg::ImportCadLayerLength(lname.clone()))).grid_column(2),
                            )).into(),
                        ];

                        for (ri, reg) in stat.closed_regions.iter().take(12).enumerate() {
                            let area_m2 = reg.area_raw * scale * scale;
                            let peri_m = reg.perimeter_raw * scale;
                            layer_children.push(
                                StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                                    TextBlock::new().text(format!("  闭合#{}: {area_m2:.2}m² (周{peri_m:.2}m)", ri + 1)).foreground(fg_acc.clone()),
                                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+面积", pal.text_primary)).on_click(context.message(AppMsg::ImportCadClosedRegion(lname.clone(), ri, false))),
                                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+装修3件套", pal.text_primary)).on_click(context.message(AppMsg::ImportCadClosedRegion(lname.clone(), ri, true))),
                                )).into(),
                            );
                        }

                        for (bname, &bcnt) in &stat.block_counts {
                            layer_children.push(
                                StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                                    TextBlock::new().text(format!("  图块 [{bname}] × {bcnt} 个")).foreground(fg_mut.clone()),
                                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+入表(个)", pal.text_primary)).on_click(context.message(AppMsg::ImportCadBlockCount(lname.clone(), bname.clone()))),
                                )).into(),
                            );
                        }

                        extract_items.push(framed_card(
                            pal.card_bg,
                            pal.border,
                            Thickness::new(8.0, 6.0, 8.0, 6.0),
                            StackPanel::new().spacing(4.0).children(layer_children),
                        ).into());
                    }

                    let extract_panel = framed_stretch(
                        pal.sidebar_bg,
                        pal.border,
                        Thickness::uniform(8.0),
                        Grid::new().children((ScrollViewer::new().content(StackPanel::new().spacing(6.0).children(extract_items)),)),
                    )
                    .grid_column(1);

                    Grid::new()
                        .rows([GridLength::Auto, GridLength::Star(1.0)])
                        .row_spacing(6.0)
                        .children((
                            cad_toolbar,
                            Grid::new()
                                .columns([GridLength::Star(1.3), GridLength::Star(1.0)])
                                .column_spacing(8.0)
                                .grid_row(1)
                                .children((canvas_box, extract_panel)),
                        ))
                } else {
                    framed_card(
                        pal.card_bg,
                        pal.border,
                        Thickness::new(32.0, 32.0, 32.0, 32.0),
                        StackPanel::new().spacing(12.0).children((
                            TextBlock::new().text("尚未导入 CAD 图纸").foreground(fg_pri.clone()).font_size(18.0),
                            TextBlock::new()
                                .text("支持导入 .dxf 及 AutoCAD/天正 .dwg 图纸。\n导入 .dwg 时将自动调用本机 AutoCAD COM / ODA 转成标准 DXF 解析；\n若遇到未炸开的天正加密实体，可在天正中运行 LCZH 导出 T3/DXF 后直接导入。")
                                .foreground(fg_mut.clone()),
                            Button::new()
                                .background(Brush::Solid(pal.accent_bg))
                                .content(btn_txt("选择并导入 DWG / DXF 图纸", white))
                                .on_click(context.message(AppMsg::PickImportCad)),
                        )),
                    )
                }
            }
        }
        .grid_column(1);

        let active_evals = evaluate_sheet(self.active_sheet(), self.doc.expr_decimals, self.doc.total_decimals);
        let mut unit_totals: BTreeMap<String, f64> = BTreeMap::new();
        for (row, ev) in self.active_sheet().rows.iter().zip(active_evals.iter()) {
            if row.kind == RowKind::Normal {
                if let Ok(val) = ev.subtotal {
                    let u = if row.unit.trim().is_empty() { "无单位".into() } else { row.unit.trim().to_string() };
                    *unit_totals.entry(u).or_insert(0.0) += val;
                }
            }
        }
        let summary_str = if unit_totals.is_empty() {
            "暂无计算项".into()
        } else {
            unit_totals.iter().map(|(u, v)| format!("{u}: {v:.3}")).collect::<Vec<_>>().join("  |  ")
        };

        let status_bar = framed_card(
            pal.card_bg,
            pal.border,
            Thickness::new(10.0, 5.0, 10.0, 5.0),
            TextBlock::new()
                .text(format!("当前表: 【{}】  |  表内汇总 -> {}  |  {}", self.active_sheet().sheet_name, summary_str, self.status_text))
                .foreground(fg_mut),
        )
        .grid_row(2);

        let root_grid = Grid::new()
            .rows([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
            .row_spacing(8.0)
            .margin(Thickness::new(10.0, 8.0, 10.0, 8.0))
            .children((
                top_bar,
                Grid::new()
                    .columns([GridLength::Pixel(260.0), GridLength::Star(1.0)])
                    .column_spacing(8.0)
                    .grid_row(1)
                    .children((sidebar, main_workspace_grid)),
                status_bar,
            ));

        let outer = Grid::new().children((
            Border::new().background(Brush::Solid(pal.window_bg)),
            root_grid,
        ));

        context.window_frame("工程算盘 v0.2 - 现代工程量计算书 & CAD取量", outer)
    }
}

fn main() {
    App::run_component::<GcspApp>(()).unwrap();
}
