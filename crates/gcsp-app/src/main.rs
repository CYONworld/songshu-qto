#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod tray;

use gcsp_cad::{load_cad_file, render_cad_preview_png, CadDocument};
use gcsp_core::templates::WizardKind;
use gcsp_core::{
    builtin_constants, evaluate_tree, formula, split_formula_terms, CalcRow, EvalRowOutput,
    ProjectDoc, RowKind, Specialty,
};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tray::{AppSettings, DragTickResult};
use windows_reactor::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum WorkspaceTab {
    TreeTable,
    Cad,
}

#[derive(Clone)]
enum AppMsg {
    InitTray,
    DragPollTick(DragTickResult),
    ToggleSettingsPanel,
    ToggleMinimizeToTray,
    ToggleDarkTheme,
    ToggleWizardPanel,
    ToggleDetailPane,
    SwitchTab(WorkspaceTab),
    SetDecimals(u8, u8),
    ResetPanelSizes,

    EditProjectName(String),
    NewProject,
    PickOpenProject,
    ProjectOpened(Result<(PathBuf, ProjectDoc), String>),
    SaveProject,
    PickSaveProject,
    ProjectSaved(Result<PathBuf, String>),
    PickExportXlsx,
    XlsxExported(Result<PathBuf, String>),

    SelectRow(usize),
    ToggleGroupCollapse(usize),
    ExpandAllGroups(bool),
    FocusTreeBranch(Option<usize>),
    ToggleFocusOnly,

    EditName(String),
    EditVarName(String),
    EditFormula(String),
    EditUnit(String),
    EditNote(String),
    SetEditUnitQuick(&'static str),
    AppendFormulaToken(&'static str),

    AddItemRow,
    AddGroupRow,
    PromoteLevel,
    DemoteLevel,
    DuplicateSelectedRow,
    MoveRowUp,
    MoveRowDown,
    DeleteSelectedRow,

    SelectWizard(WizardKind),
    EditWizardField(usize, String),
    ApplyWizardToTree,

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
fn msg_edit_name(s: Rc<str>) -> AppMsg { AppMsg::EditName(s.to_string()) }
fn msg_edit_var_name(s: Rc<str>) -> AppMsg { AppMsg::EditVarName(s.to_string()) }
fn msg_edit_formula(s: Rc<str>) -> AppMsg { AppMsg::EditFormula(s.to_string()) }
fn msg_edit_unit(s: Rc<str>) -> AppMsg { AppMsg::EditUnit(s.to_string()) }
fn msg_edit_note(s: Rc<str>) -> AppMsg { AppMsg::EditNote(s.to_string()) }
fn msg_wiz0(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(0, s.to_string()) }
fn msg_wiz1(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(1, s.to_string()) }
fn msg_wiz2(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(2, s.to_string()) }
fn msg_wiz3(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(3, s.to_string()) }
fn msg_wiz4(s: Rc<str>) -> AppMsg { AppMsg::EditWizardField(4, s.to_string()) }

/// 严格 7 列对齐基准：编号/项目名称/计算公式/备注 左对齐；单位/引用代码 居中；工程量 右对齐
fn table_cols() -> [GridLength; 7] {
    [
        GridLength::Pixel(78.0),  // 0: 编号 (左对齐)
        GridLength::Pixel(195.0), // 1: 项目名称 (左对齐)
        GridLength::Star(1.35),   // 2: 计算公式 (左对齐)
        GridLength::Pixel(58.0),  // 3: 单位 (居中)
        GridLength::Pixel(108.0), // 4: 工程量 (右对齐)
        GridLength::Pixel(82.0),  // 5: 引用代码 (居中)
        GridLength::Star(0.65),   // 6: 备注 (左对齐)
    ]
}

struct ThemePalette {
    canvas_bg: Color,
    sidebar_bg: Color,
    surface_bg: Color,
    header_bg: Color,
    toolbar_bg: Color,
    btn_bg: Color,
    btn_active_bg: Color,
    row_even: Color,
    row_odd: Color,
    row_sel: Color,
    sel_bar: Color,
    grp0_bg: Color,
    grp1_bg: Color,
    grp2_bg: Color,
    grid_line: Color,
    border: Color,
    text_pri: Color,
    text_mut: Color,
    text_acc: Color,
    text_qty: Color,
}

impl ThemePalette {
    fn for_mode(is_dark: bool) -> Self {
        if is_dark {
            Self {
                canvas_bg: Color::argb(255, 22, 24, 29),
                sidebar_bg: Color::argb(255, 27, 30, 37),
                surface_bg: Color::argb(255, 29, 32, 39),
                header_bg: Color::argb(255, 35, 39, 48),
                toolbar_bg: Color::argb(255, 28, 31, 38),
                btn_bg: Color::argb(255, 42, 47, 57),
                btn_active_bg: Color::argb(255, 36, 58, 92),
                row_even: Color::argb(255, 29, 32, 39),
                row_odd: Color::argb(255, 33, 37, 45),
                row_sel: Color::argb(255, 30, 50, 82),
                sel_bar: Color::argb(255, 96, 165, 250),
                grp0_bg: Color::argb(255, 35, 43, 56),
                grp1_bg: Color::argb(255, 32, 38, 49),
                grp2_bg: Color::argb(255, 30, 35, 44),
                grid_line: Color::argb(255, 44, 50, 62),
                border: Color::argb(255, 52, 59, 72),
                text_pri: Color::argb(255, 231, 236, 244),
                text_mut: Color::argb(255, 148, 160, 178),
                text_acc: Color::argb(255, 118, 178, 255),
                text_qty: Color::argb(255, 147, 197, 253),
            }
        } else {
            Self {
                canvas_bg: Color::argb(255, 244, 246, 249),
                sidebar_bg: Color::argb(255, 248, 250, 252),
                surface_bg: Color::argb(255, 255, 255, 255),
                header_bg: Color::argb(255, 239, 243, 248),
                toolbar_bg: Color::argb(255, 255, 255, 255),
                btn_bg: Color::argb(255, 241, 245, 249),
                btn_active_bg: Color::argb(255, 224, 236, 255),
                row_even: Color::argb(255, 255, 255, 255),
                row_odd: Color::argb(255, 250, 251, 253),
                row_sel: Color::argb(255, 224, 236, 255),
                sel_bar: Color::argb(255, 37, 99, 235),
                grp0_bg: Color::argb(255, 232, 238, 245),
                grp1_bg: Color::argb(255, 241, 245, 250),
                grp2_bg: Color::argb(255, 247, 249, 252),
                grid_line: Color::argb(255, 229, 233, 240),
                border: Color::argb(255, 218, 225, 234),
                text_pri: Color::argb(255, 30, 41, 59),
                text_mut: Color::argb(255, 100, 116, 139),
                text_acc: Color::argb(255, 30, 64, 175),
                text_qty: Color::argb(255, 29, 78, 216),
            }
        }
    }
}

fn round_card(bg: Color, border: Color, pad: Thickness, radius: f64, inner: impl Into<View>) -> Grid {
    Grid::new().children((
        Border::new()
            .background(Brush::Solid(bg))
            .border_brush(Brush::Solid(border))
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(CornerRadius::uniform(radius)),
        StackPanel::new().margin(pad).children((inner.into(),)),
    ))
}

fn round_stretch(bg: Color, border: Color, pad: Thickness, radius: f64, inner: Grid) -> Grid {
    Grid::new().children((
        Border::new()
            .background(Brush::Solid(bg))
            .border_brush(Brush::Solid(border))
            .border_thickness(Thickness::uniform(1.0))
            .corner_radius(CornerRadius::uniform(radius)),
        inner.margin(pad),
    ))
}

fn btn_txt(label: &str, color: Color) -> TextBlock {
    TextBlock::new().text(label).foreground(Brush::Solid(color)).font_size(12.5)
}

fn flat_cell(col: i32, text: &str, fg: Color, align: HorizontalAlignment) -> TextBlock {
    TextBlock::new()
        .text(text)
        .foreground(Brush::Solid(fg))
        .font_size(12.5)
        .horizontal_alignment(align)
        .vertical_alignment(VerticalAlignment::Center)
        .margin(Thickness::new(8.0, 5.0, 8.0, 5.0))
        .grid_column(col)
}

fn instant_select_row(bg: Color, is_sel: bool, sel_bar: Color, line_color: Color, inner: Grid, on_click: Callback<()>) -> Grid {
    let mut children: Vec<View> = vec![Border::new().background(Brush::Solid(bg)).into()];
    if is_sel {
        children.push(
            Border::new().background(Brush::Solid(sel_bar)).width(3.0).horizontal_alignment(HorizontalAlignment::Left).into(),
        );
    }
    children.push(
        Button::new()
            .horizontal_alignment(HorizontalAlignment::Stretch)
            .horizontal_content_alignment(HorizontalAlignment::Stretch)
            .padding(Thickness::uniform(0.0))
            .background(Brush::Solid(Color::transparent()))
            .content(inner)
            .on_click(on_click)
            .into(),
    );
    children.push(
        Border::new().background(Brush::Solid(line_color)).height(1.0).vertical_alignment(VerticalAlignment::Bottom).into(),
    );
    Grid::new().children(children)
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
            specialty: Specialty::Civil, var_name: String::new(), name: String::new(),
            formula: String::new(), count_expr: "1".into(), unit: "m³".into(), note: String::new(),
        }
    }
}

struct GcspApp {
    settings: AppSettings,
    show_settings: bool,
    active_drag_edge: u8,
    tab: WorkspaceTab,
    doc: ProjectDoc,
    cached_evals: Vec<EvalRowOutput>,
    cached_summary: String,
    selected_row_idx: Option<usize>,
    focus_group_idx: Option<usize>,
    focus_only: bool,
    current_file: Option<PathBuf>,
    draft: DraftRow,
    status_text: String,

    wizard_kind: WizardKind,
    wizard_vals: [String; 5],
    wizard_preview: String,

    cad_doc: Option<CadDocument>,
    cad_mm_to_m: bool,
    cad_zoom: f64,
    cad_pan_x: f64,
    cad_pan_y: f64,
    cad_preview_path: Option<PathBuf>,
    cad_render_seq: u64,
}

impl GcspApp {
    fn schedule_drag_poll(context: &ComponentContext<Self>, fast: bool) {
        let sleep_ms = if fast { 16 } else { 45 };
        context.spawn_background(move |_| {
            std::thread::sleep(Duration::from_millis(sleep_ms));
            AppMsg::DragPollTick(tray::sample_edge_drag())
        });
    }

    fn recalc_cache(&mut self) {
        self.cached_evals = evaluate_tree(&self.doc);
        let mut unit_totals: BTreeMap<String, f64> = BTreeMap::new();
        for (row, ev) in self.doc.rows.iter().zip(self.cached_evals.iter()) {
            if row.kind == RowKind::Item {
                if let Ok(val) = ev.subtotal {
                    let u = if row.unit.trim().is_empty() { "无单位".into() } else { row.unit.trim().to_string() };
                    *unit_totals.entry(u).or_insert(0.0) += val;
                }
            }
        }
        self.cached_summary = if unit_totals.is_empty() {
            "暂无计算项".into()
        } else {
            unit_totals.iter().map(|(u, v)| format!("{u}: {v:.3}")).collect::<Vec<_>>().join("  |  ")
        };
    }

    fn refresh_wizard_preview(&mut self) {
        let (_, target_lvl, _) = self.target_insert_pos_and_level();
        let rows = self.wizard_kind.build_rows(target_lvl, &self.wizard_vals);
        self.wizard_preview = rows.first().map(|r| format!("将生成:\n{}", r.formula)).unwrap_or_default();
    }

    fn load_row_into_draft(&mut self, row_idx: usize) {
        if let Some(row) = self.doc.rows.get(row_idx).cloned() {
            self.draft = DraftRow {
                specialty: row.specialty, var_name: row.var_name, name: row.name,
                formula: row.formula, count_expr: row.count_expr, unit: row.unit, note: row.note,
            };
        }
    }

    fn sync_draft_and_recalc(&mut self) {
        if let Some(idx) = self.selected_row_idx {
            if let Some(existing) = self.doc.rows.get(idx).cloned() {
                self.doc.rows[idx] = CalcRow {
                    kind: existing.kind, level: existing.level, collapsed: existing.collapsed,
                    specialty: self.draft.specialty, var_name: self.draft.var_name.trim().to_string(),
                    name: self.draft.name.clone(), formula: self.draft.formula.clone(),
                    count_expr: self.draft.count_expr.clone(), unit: self.draft.unit.clone(),
                    note: self.draft.note.clone(),
                };
                self.recalc_cache();
            }
        }
    }

    fn selected_is_group(&self) -> bool {
        self.selected_row_idx.and_then(|i| self.doc.rows.get(i)).map(|r| r.kind == RowKind::Group).unwrap_or(false)
    }

    fn target_insert_pos_and_level(&self) -> (usize, u8, Specialty) {
        if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
            let r = &self.doc.rows[idx];
            if r.kind == RowKind::Group { ((idx + 1).min(self.doc.rows.len()), (r.level + 1).min(3), r.specialty) }
            else { ((idx + 1).min(self.doc.rows.len()), r.level, r.specialty) }
        } else { (self.doc.rows.len(), 1, Specialty::Civil) }
    }

    fn branch_range(&self, g_idx: usize) -> std::ops::Range<usize> {
        let n = self.doc.rows.len();
        if g_idx >= n { return 0..n; }
        let g_lvl = self.doc.rows[g_idx].level;
        let mut end = g_idx + 1;
        while end < n && self.doc.rows[end].level > g_lvl { end += 1; }
        g_idx..end
    }

    fn load_wizard_defaults(&mut self, kind: WizardKind) {
        self.wizard_kind = kind;
        let f = kind.fields();
        self.wizard_vals = [f[0].1.to_string(), f[1].1.to_string(), f[2].1.to_string(), f[3].1.to_string(), f[4].1.to_string()];
        self.refresh_wizard_preview();
    }

    fn fx_status_text(&self) -> String {
        if self.selected_is_group() { return "分组汇总".into(); }
        if let Some(idx) = self.selected_row_idx {
            if let Some(ev) = self.cached_evals.get(idx) {
                return match &ev.subtotal {
                    Ok(sub_v) => format!("= {sub_v:.3} {}", self.draft.unit),
                    Err(e) => format!("错误: {e}"),
                };
            }
        }
        String::new()
    }

    fn rerender_cad_preview(&mut self) {
        let Some(ref cad) = self.cad_doc else { return };
        if let Some(old) = self.cad_preview_path.take() { let _ = std::fs::remove_file(old); }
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

    fn cad_scale_len(&self) -> f64 { if self.cad_mm_to_m { 0.001 } else { 1.0 } }
}

impl Component for GcspApp {
    type Input = ();
    type Message = AppMsg;

    fn create(_input: &(), context: &ComponentContext<Self>) -> Self {
        let settings = tray::load_settings();
        context.spawn_background(|_| {
            std::thread::sleep(Duration::from_millis(500));
            AppMsg::InitTray
        });
        Self::schedule_drag_poll(context, false);

        let mut app = Self {
            settings,
            show_settings: false,
            active_drag_edge: 0,
            tab: WorkspaceTab::TreeTable,
            doc: ProjectDoc::default(),
            cached_evals: Vec::new(),
            cached_summary: String::new(),
            selected_row_idx: Some(2),
            focus_group_idx: None,
            focus_only: false,
            current_file: None,
            draft: DraftRow::default(),
            status_text: "拖拽各面板间的蓝灰分隔条可自由拉伸大小 · 单击行原地编辑".into(),
            wizard_kind: WizardKind::PitEarthwork,
            wizard_vals: Default::default(),
            wizard_preview: String::new(),
            cad_doc: None,
            cad_mm_to_m: true,
            cad_zoom: 1.0,
            cad_pan_x: 0.0,
            cad_pan_y: 0.0,
            cad_preview_path: None,
            cad_render_seq: 0,
        };
        app.recalc_cache();
        app.load_row_into_draft(2);
        app.load_wizard_defaults(WizardKind::PitEarthwork);
        app
    }

    fn update(&mut self, message: AppMsg, context: &ComponentContext<Self>) {
        match message {
            AppMsg::InitTray => {
                tray::install_tray_hook_on_ui();
                tray::sync_layout_snapshot(&self.settings, self.show_settings);
            }
            AppMsg::DragPollTick(tick) => {
                let mut fast = tick.active_mode != 0;
                if self.active_drag_edge != tick.active_mode {
                    self.active_drag_edge = tick.active_mode;
                }
                if let Some((lw, rw, pct, dh, finished)) = tick.changed {
                    self.settings.left_width = lw;
                    self.settings.right_width = rw;
                    self.settings.left_tree_pct = pct;
                    self.settings.detail_height = dh;
                    fast = !finished;
                    if finished { tray::save_settings(&self.settings); }
                }
                Self::schedule_drag_poll(context, fast);
            }
            AppMsg::ToggleSettingsPanel => {
                self.show_settings = !self.show_settings;
                tray::sync_layout_snapshot(&self.settings, self.show_settings);
            }
            AppMsg::ToggleMinimizeToTray => {
                self.settings.minimize_to_tray = !self.settings.minimize_to_tray;
                tray::save_settings(&self.settings);
            }
            AppMsg::ToggleDarkTheme => {
                self.settings.is_dark = !self.settings.is_dark;
                tray::save_settings(&self.settings);
            }
            AppMsg::ToggleWizardPanel => {
                self.settings.show_wizard = !self.settings.show_wizard;
                tray::save_settings(&self.settings);
                tray::sync_layout_snapshot(&self.settings, self.show_settings);
            }
            AppMsg::ToggleDetailPane => {
                self.settings.show_detail_pane = !self.settings.show_detail_pane;
                tray::save_settings(&self.settings);
                tray::sync_layout_snapshot(&self.settings, self.show_settings);
            }
            AppMsg::ResetPanelSizes => {
                self.settings.left_width = 235.0;
                self.settings.right_width = 280.0;
                self.settings.left_tree_pct = 58.0;
                self.settings.detail_height = 150.0;
                tray::save_settings(&self.settings);
                tray::sync_layout_snapshot(&self.settings, self.show_settings);
            }
            AppMsg::SwitchTab(t) => self.tab = t,
            AppMsg::SetDecimals(e, t) => { self.doc.expr_decimals = e; self.doc.total_decimals = t; self.recalc_cache(); }
            AppMsg::EditProjectName(s) => self.doc.project_name = s,

            AppMsg::NewProject => {
                self.doc = ProjectDoc {
                    project_name: "新建工程计算书".into(),
                    expr_decimals: self.doc.expr_decimals,
                    total_decimals: self.doc.total_decimals,
                    rows: vec![
                        CalcRow::group(0, Specialty::Civil, "土建工程"),
                        CalcRow::item(1, Specialty::Civil, "V1", "现浇基础混凝土", "2.0*2.0*0.4", "1", "m³", ""),
                    ],
                };
                self.selected_row_idx = Some(1);
                self.focus_group_idx = None;
                self.focus_only = false;
                self.current_file = None;
                self.recalc_cache();
                self.load_row_into_draft(1);
                self.tab = WorkspaceTab::TreeTable;
            }
            AppMsg::PickOpenProject => {
                context.spawn_background(|_| {
                    let picked = rfd::FileDialog::new().set_title("打开工程算盘文件").add_filter("工程算盘文件", &["gcsp", "json"]).pick_file();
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
                self.focus_group_idx = None;
                self.focus_only = false;
                self.selected_row_idx = if self.doc.rows.is_empty() { None } else { Some(0) };
                self.recalc_cache();
                if let Some(i) = self.selected_row_idx { self.load_row_into_draft(i); }
                self.current_file = Some(path.clone());
                self.tab = WorkspaceTab::TreeTable;
                self.status_text = format!("已打开: {}", path.display());
            }
            AppMsg::ProjectOpened(Err(e)) => self.status_text = e,
            AppMsg::SaveProject => {
                if let Some(path) = self.current_file.clone() {
                    if let Ok(json) = serde_json::to_string_pretty(&self.doc) {
                        match std::fs::write(&path, json) {
                            Ok(_) => self.status_text = format!("已保存: {}", path.display()),
                            Err(e) => self.status_text = format!("保存失败: {e}"),
                        }
                    }
                } else { self.update(AppMsg::PickSaveProject, context); }
            }
            AppMsg::PickSaveProject => {
                let json = serde_json::to_string_pretty(&self.doc).unwrap_or_default();
                let default_fn = format!("{}.gcsp", self.doc.project_name);
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new().set_title("保存工程算盘文件").add_filter("工程算盘文件", &["gcsp"]).set_file_name(&default_fn).save_file();
                    match picked {
                        Some(path) => match std::fs::write(&path, json) {
                            Ok(_) => AppMsg::ProjectSaved(Ok(path)),
                            Err(e) => AppMsg::ProjectSaved(Err(format!("保存失败: {e}"))),
                        },
                        None => AppMsg::ProjectSaved(Err("已取消保存".into())),
                    }
                });
            }
            AppMsg::ProjectSaved(Ok(path)) => { self.current_file = Some(path.clone()); self.status_text = format!("已保存: {}", path.display()); }
            AppMsg::ProjectSaved(Err(e)) => self.status_text = e,
            AppMsg::PickExportXlsx => {
                let doc_clone = self.doc.clone();
                context.spawn_background(move |_| {
                    let picked = rfd::FileDialog::new().set_title("导出 7列树状 Excel 计算书").add_filter("Excel 工作簿", &["xlsx"]).set_file_name(format!("{}.xlsx", doc_clone.project_name)).save_file();
                    match picked {
                        Some(path) => match gcsp_export::export_to_xlsx(&doc_clone, &path) {
                            Ok(_) => AppMsg::XlsxExported(Ok(path)),
                            Err(e) => AppMsg::XlsxExported(Err(e)),
                        },
                        None => AppMsg::XlsxExported(Err("已取消导出".into())),
                    }
                });
            }
            AppMsg::XlsxExported(Ok(path)) => self.status_text = format!("Excel 已导出: {}", path.display()),
            AppMsg::XlsxExported(Err(e)) => self.status_text = e,

            AppMsg::SelectRow(idx) => {
                if idx < self.doc.rows.len() && self.selected_row_idx != Some(idx) {
                    self.selected_row_idx = Some(idx);
                    self.load_row_into_draft(idx);
                }
            }
            AppMsg::ToggleGroupCollapse(idx) => {
                if let Some(r) = self.doc.rows.get_mut(idx) {
                    if r.kind == RowKind::Group { r.collapsed = !r.collapsed; self.recalc_cache(); }
                }
            }
            AppMsg::ExpandAllGroups(expand) => {
                for r in &mut self.doc.rows { if r.kind == RowKind::Group { r.collapsed = !expand; } }
                self.recalc_cache();
            }
            AppMsg::FocusTreeBranch(opt_idx) => {
                self.focus_group_idx = opt_idx;
                if let Some(idx) = opt_idx {
                    self.selected_row_idx = Some(idx);
                    self.load_row_into_draft(idx);
                    if let Some(r) = self.doc.rows.get_mut(idx) { r.collapsed = false; }
                    self.recalc_cache();
                } else { self.focus_only = false; }
                self.tab = WorkspaceTab::TreeTable;
            }
            AppMsg::ToggleFocusOnly => { if self.focus_group_idx.is_some() { self.focus_only = !self.focus_only; } }

            AppMsg::EditName(s) => { self.draft.name = s; self.sync_draft_and_recalc(); }
            AppMsg::EditVarName(s) => { if !self.selected_is_group() { self.draft.var_name = s; self.sync_draft_and_recalc(); } }
            AppMsg::EditFormula(s) => { if !self.selected_is_group() { self.draft.formula = s; self.sync_draft_and_recalc(); } }
            AppMsg::EditUnit(s) => { if !self.selected_is_group() { self.draft.unit = s; self.sync_draft_and_recalc(); } }
            AppMsg::EditNote(s) => { self.draft.note = s; self.sync_draft_and_recalc(); }
            AppMsg::SetEditUnitQuick(u) => { if !self.selected_is_group() { self.draft.unit = u.to_string(); self.sync_draft_and_recalc(); } }
            AppMsg::AppendFormulaToken(tok) => {
                if !self.selected_is_group() { self.draft.formula.push_str(tok); self.sync_draft_and_recalc(); }
            }

            AppMsg::AddItemRow => {
                let (pos, lvl, spec) = self.target_insert_pos_and_level();
                let u = match spec { Specialty::Mep => "m", Specialty::Rebar => "kg", Specialty::Decoration => "m²", Specialty::Civil => "m³" };
                self.doc.rows.insert(pos, CalcRow::item(lvl, spec, "", "新算量项目", "1.0*1.0", "1", u, ""));
                self.selected_row_idx = Some(pos);
                self.recalc_cache();
                self.load_row_into_draft(pos);
            }
            AppMsg::AddGroupRow => {
                let (pos, lvl, spec) = if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    let r = &self.doc.rows[idx];
                    if r.kind == RowKind::Group { (self.branch_range(idx).end, (r.level + 1).min(3), r.specialty) }
                    else { ((idx + 1).min(self.doc.rows.len()), r.level, r.specialty) }
                } else { (self.doc.rows.len(), 0, Specialty::Civil) };
                self.doc.rows.insert(pos, CalcRow::group(lvl, spec, "新建分部"));
                self.selected_row_idx = Some(pos);
                self.recalc_cache();
                self.load_row_into_draft(pos);
            }
            AppMsg::PromoteLevel => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    if self.doc.rows[idx].level > 0 { self.doc.rows[idx].level -= 1; self.recalc_cache(); }
                }
            }
            AppMsg::DemoteLevel => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    if self.doc.rows[idx].level < 3 { self.doc.rows[idx].level += 1; self.recalc_cache(); }
                }
            }
            AppMsg::DuplicateSelectedRow => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    let mut copy = self.doc.rows[idx].clone();
                    copy.var_name.clear();
                    self.doc.rows.insert(idx + 1, copy);
                    self.selected_row_idx = Some(idx + 1);
                    self.recalc_cache();
                    self.load_row_into_draft(idx + 1);
                }
            }
            AppMsg::MoveRowUp => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i > 0 && i < self.doc.rows.len()) {
                    self.doc.rows.swap(idx, idx - 1);
                    self.selected_row_idx = Some(idx - 1);
                    self.recalc_cache();
                    self.load_row_into_draft(idx - 1);
                }
            }
            AppMsg::MoveRowDown => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i + 1 < self.doc.rows.len()) {
                    self.doc.rows.swap(idx, idx + 1);
                    self.selected_row_idx = Some(idx + 1);
                    self.recalc_cache();
                    self.load_row_into_draft(idx + 1);
                }
            }
            AppMsg::DeleteSelectedRow => {
                if let Some(idx) = self.selected_row_idx.filter(|&i| i < self.doc.rows.len()) {
                    self.doc.rows.remove(idx);
                    if self.focus_group_idx == Some(idx) { self.focus_group_idx = None; self.focus_only = false; }
                    let len = self.doc.rows.len();
                    self.selected_row_idx = if len == 0 { None } else { Some(idx.min(len - 1)) };
                    self.recalc_cache();
                    if let Some(ni) = self.selected_row_idx { self.load_row_into_draft(ni); }
                }
            }

            AppMsg::SelectWizard(kind) => self.load_wizard_defaults(kind),
            AppMsg::EditWizardField(idx, val) => { if idx < 5 { self.wizard_vals[idx] = val; self.refresh_wizard_preview(); } }
            AppMsg::ApplyWizardToTree => {
                let (mut pos, lvl, _) = self.target_insert_pos_and_level();
                let rows = self.wizard_kind.build_rows(lvl, &self.wizard_vals);
                let cnt = rows.len();
                for r in rows { self.doc.rows.insert(pos, r); pos += 1; }
                let last = pos.saturating_sub(1);
                self.selected_row_idx = Some(last);
                self.recalc_cache();
                self.load_row_into_draft(last);
                self.status_text = format!("已插入【{}】共 {cnt} 行", self.wizard_kind.title());
            }

            AppMsg::PickImportCad => {
                context.spawn_background(|_| {
                    let picked = rfd::FileDialog::new().set_title("导入 AutoCAD / 天正图纸 (.dwg / .dxf)").add_filter("CAD 图纸", &["dwg", "dxf"]).pick_file();
                    match picked { Some(path) => AppMsg::CadLoaded(load_cad_file(&path)), None => AppMsg::CadLoaded(Err("已取消导入图纸".into())) }
                });
            }
            AppMsg::CadLoaded(Ok(cad)) => {
                self.status_text = format!("{} | {}图层 {}图元", cad.note, cad.layers.len(), cad.primitives.len());
                self.cad_doc = Some(cad);
                self.cad_zoom = 1.0; self.cad_pan_x = 0.0; self.cad_pan_y = 0.0;
                self.tab = WorkspaceTab::Cad;
                self.rerender_cad_preview();
            }
            AppMsg::CadLoaded(Err(e)) => self.status_text = e,
            AppMsg::SetCadUnitMmToM(mm) => self.cad_mm_to_m = mm,
            AppMsg::ToggleCadLayer(name) => {
                if let Some(ref mut cad) = self.cad_doc { if let Some(l) = cad.layers.get_mut(&name) { l.visible = !l.visible; } }
                self.rerender_cad_preview();
            }
            AppMsg::CadZoom(f) => { self.cad_zoom = (self.cad_zoom * f).clamp(0.25, 20.0); self.rerender_cad_preview(); }
            AppMsg::CadPan(dx, dy) => { self.cad_pan_x += dx / self.cad_zoom; self.cad_pan_y += dy / self.cad_zoom; self.rerender_cad_preview(); }
            AppMsg::CadResetView => { self.cad_zoom = 1.0; self.cad_pan_x = 0.0; self.cad_pan_y = 0.0; self.rerender_cad_preview(); }
            AppMsg::ImportCadLayerLength(lname) => {
                let scale = self.cad_scale_len();
                if let Some((len_m, cnt)) = self.cad_doc.as_ref().and_then(|c| c.layers.get(&lname)).map(|l| (l.total_length_raw * scale, l.entity_count)) {
                    let (pos, lvl, spec) = self.target_insert_pos_and_level();
                    self.doc.rows.insert(pos, CalcRow::item(lvl, spec, "", format!("图层[{lname}]线长"), format!("{len_m:.3}[共{cnt}根]"), "1", "m", "CAD提取"));
                    self.selected_row_idx = Some(pos);
                    self.recalc_cache();
                    self.load_row_into_draft(pos);
                }
            }
            AppMsg::ImportCadClosedRegion(lname, ridx, combo) => {
                let scale = self.cad_scale_len();
                if let Some((a, p)) = self.cad_doc.as_ref().and_then(|c| c.layers.get(&lname)).and_then(|l| l.closed_regions.get(ridx)).map(|r| (r.area_raw * scale * scale, r.perimeter_raw * scale)) {
                    let (mut pos, lvl, spec) = self.target_insert_pos_and_level();
                    if combo {
                        self.doc.rows.insert(pos, CalcRow::item(lvl, Specialty::Decoration, "", format!("房间地面({lname}#{})", ridx + 1), format!("{a:.3}[闭合面积]"), "1", "m²", "")); pos += 1;
                        self.doc.rows.insert(pos, CalcRow::item(lvl, Specialty::Decoration, "", format!("踢脚线({lname}#{})", ridx + 1), format!("{p:.3}[周长]-0.9[门]"), "0.15", "m²", "")); pos += 1;
                        self.doc.rows.insert(pos, CalcRow::item(lvl, Specialty::Decoration, "", format!("墙面涂料({lname}#{})", ridx + 1), format!("{p:.3}*2.8-0.9*2.1-1.8*1.5"), "1", "m²", ""));
                    } else {
                        self.doc.rows.insert(pos, CalcRow::item(lvl, spec, "", format!("闭合面积({lname}#{})", ridx + 1), format!("{a:.3}[周长{p:.2}m]"), "1", "m²", ""));
                    }
                    self.selected_row_idx = Some(pos);
                    self.recalc_cache();
                    self.load_row_into_draft(pos);
                }
            }
            AppMsg::ImportCadBlockCount(lname, bname) => {
                if let Some(n) = self.cad_doc.as_ref().and_then(|c| c.layers.get(&lname)).and_then(|l| l.block_counts.get(&bname)).copied() {
                    let (pos, lvl, spec) = self.target_insert_pos_and_level();
                    self.doc.rows.insert(pos, CalcRow::item(lvl, spec, "", format!("图块[{bname}]"), format!("{n}[计数]"), "1", "个", "CAD提取"));
                    self.selected_row_idx = Some(pos);
                    self.recalc_cache();
                    self.load_row_into_draft(pos);
                }
            }
        }
    }

    fn view(&self, _input: &(), context: &mut ViewContext<Self>) -> View {
        let pal = ThemePalette::for_mode(self.settings.is_dark);
        let fg_pri = Brush::Solid(pal.text_pri);
        let fg_mut = Brush::Solid(pal.text_mut);
        let fg_acc = Brush::Solid(pal.text_acc);
        let evals = &self.cached_evals;
        let handle_col = |id: u8| if self.active_drag_edge == id { pal.sel_bar } else { pal.border };

        // 1. 顶部工具栏
        let top_bar = round_card(
            pal.toolbar_bg, pal.border, Thickness::new(10.0, 6.0, 10.0, 6.0), 8.0,
            Grid::new().columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto]).column_spacing(12.0).children((
                StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).grid_column(0).children((
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("新建", pal.text_pri)).on_click(context.message(AppMsg::NewProject)),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("打开", pal.text_pri)).on_click(context.message(AppMsg::PickOpenProject)),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("保存", pal.text_pri)).on_click(context.message(AppMsg::SaveProject)),
                    Button::new().background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("导出 Excel", pal.text_acc)).on_click(context.message(AppMsg::PickExportXlsx)),
                )),
                StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).grid_column(1).children((
                    Button::new().background(Brush::Solid(if self.tab == WorkspaceTab::TreeTable { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt("计算书编辑", if self.tab == WorkspaceTab::TreeTable { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::SwitchTab(WorkspaceTab::TreeTable))),
                    Button::new().background(Brush::Solid(if self.tab == WorkspaceTab::Cad { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt("CAD 图纸", if self.tab == WorkspaceTab::Cad { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::SwitchTab(WorkspaceTab::Cad))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("导入 DWG/DXF", pal.text_pri)).on_click(context.message(AppMsg::PickImportCad)),
                )),
                StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).grid_column(2).children((
                    Button::new().background(Brush::Solid(if self.settings.show_detail_pane { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt(if self.settings.show_detail_pane { "隐藏拓展窗" } else { "算式拓展窗" }, if self.settings.show_detail_pane { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::ToggleDetailPane)),
                    Button::new().background(Brush::Solid(if self.settings.show_wizard { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt(if self.settings.show_wizard { "隐藏向导" } else { "公式向导" }, if self.settings.show_wizard { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::ToggleWizardPanel)),
                    Button::new().background(Brush::Solid(if self.show_settings { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt("⚙ 设置", if self.show_settings { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::ToggleSettingsPanel)),
                )),
            )),
        ).grid_row(0);

        let settings_bar = if self.show_settings {
            round_card(
                pal.grp1_bg, pal.border, Thickness::new(12.0, 8.0, 12.0, 8.0), 8.0,
                StackPanel::new().orientation(Orientation::Horizontal).spacing(10.0).children((
                    Button::new().background(Brush::Solid(if self.settings.minimize_to_tray { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt(if self.settings.minimize_to_tray { "☑ 关闭时最小化到托盘" } else { "☐ 关闭时最小化到托盘" }, pal.text_acc)).on_click(context.message(AppMsg::ToggleMinimizeToTray)),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt(if self.settings.is_dark { "外观：石墨深色（切浅色）" } else { "外观：冰蓝浅色（切深色）" }, pal.text_pri)).on_click(context.message(AppMsg::ToggleDarkTheme)),
                    Button::new().background(Brush::Solid(if self.doc.total_decimals == 3 { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt("精度 3 位", pal.text_pri)).on_click(context.message(AppMsg::SetDecimals(4, 3))),
                    Button::new().background(Brush::Solid(if self.doc.total_decimals == 2 { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt("精度 2 位", pal.text_pri)).on_click(context.message(AppMsg::SetDecimals(4, 2))),
                    Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("重置所有面板尺寸", pal.text_acc)).on_click(context.message(AppMsg::ResetPanelSizes)),
                )),
            )
        } else { Grid::new() }.grid_row(1);

        // 2. 左侧栏
        let mut tree_nav_btns: Vec<View> = vec![
            instant_select_row(
                if self.focus_group_idx.is_none() { pal.row_sel } else { pal.surface_bg },
                self.focus_group_idx.is_none(), pal.sel_bar, pal.grid_line,
                Grid::new().children((TextBlock::new().text("⊞ 全部工程总表").foreground(fg_acc.clone()).font_size(12.5).margin(Thickness::new(10.0, 5.0, 6.0, 5.0)),)),
                context.message(AppMsg::FocusTreeBranch(None)),
            ).into(),
        ];
        for (idx, (row, ev)) in self.doc.rows.iter().zip(evals.iter()).enumerate() {
            if row.kind != RowKind::Group { continue; }
            let is_sel = self.focus_group_idx == Some(idx);
            let indent = "  ".repeat(row.level as usize);
            let arrow = if row.collapsed { "▶" } else { "▼" };
            tree_nav_btns.push(instant_select_row(
                if is_sel { pal.row_sel } else { pal.surface_bg }, is_sel, pal.sel_bar, pal.grid_line,
                Grid::new().children((TextBlock::new().text(format!("{indent}{arrow} {} {}", ev.tree_code, row.name)).foreground(fg_pri.clone()).font_size(12.0).margin(Thickness::new(10.0, 5.0, 6.0, 5.0)),)),
                context.message(AppMsg::FocusTreeBranch(Some(idx))),
            ).into());
        }

        let const_views: Vec<View> = builtin_constants().into_iter().map(|(sym, val, unit)| {
            instant_select_row(
                pal.surface_bg, false, pal.sel_bar, pal.grid_line,
                Grid::new().columns([GridLength::Pixel(46.0), GridLength::Star(1.0), GridLength::Auto]).margin(Thickness::new(8.0, 4.0, 8.0, 4.0)).children((
                    TextBlock::new().text(sym).foreground(fg_acc.clone()).font_size(12.0).grid_column(0),
                    TextBlock::new().text(format!("{val:.3}")).foreground(fg_pri.clone()).font_size(12.0).grid_column(1),
                    TextBlock::new().text(unit).foreground(fg_mut.clone()).font_size(11.0).grid_column(2),
                )),
                context.message(AppMsg::AppendFormulaToken(sym)),
            ).into()
        }).collect();

        let top_tree_ratio = self.settings.left_tree_pct.clamp(22.0, 82.0);
        let bot_const_ratio = (100.0 - top_tree_ratio).max(18.0);
        let sidebar = Grid::new()
            .rows([GridLength::Star(top_tree_ratio), GridLength::Pixel(8.0), GridLength::Star(bot_const_ratio)])
            .grid_column(0)
            .children((
                round_stretch(
                    pal.sidebar_bg, pal.border, Thickness::uniform(8.0), 8.0,
                    Grid::new().rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0)]).row_spacing(6.0).children((
                        TextBox::new().text(self.doc.project_name.as_str()).on_text_changed(context.callback(msg_project_name)).grid_row(0),
                        TextBlock::new().text("工程目录树").foreground(fg_mut.clone()).font_size(11.5).grid_row(1),
                        ScrollViewer::new().grid_row(2).content(StackPanel::new().spacing(0.0).children(tree_nav_btns)),
                    )),
                ).grid_row(0),
                Border::new().background(Brush::Solid(handle_col(3))).height(3.0).corner_radius(CornerRadius::uniform(2.0)).margin(Thickness::new(36.0, 2.0, 36.0, 2.0)).grid_row(1),
                round_stretch(
                    pal.sidebar_bg, pal.border, Thickness::uniform(8.0), 8.0,
                    Grid::new().rows([GridLength::Auto, GridLength::Star(1.0)]).row_spacing(4.0).children((
                        TextBlock::new().text("常用常量代码（点击插入）").foreground(fg_mut.clone()).font_size(11.5).grid_row(0),
                        ScrollViewer::new().grid_row(1).content(StackPanel::new().spacing(0.0).children(const_views)),
                    )),
                ).grid_row(2),
            ));

        // 3. 中央工作区：严格 7 列对齐表格 + 下方可拖拽「计算式拓展窗口」
        let center_workspace: Grid = match self.tab {
            WorkspaceTab::TreeTable => {
                let focus_range = if self.focus_only { self.focus_group_idx.map(|g| self.branch_range(g)) } else { None };
                let table_cmd_bar = round_card(
                    pal.toolbar_bg, pal.border, Thickness::new(8.0, 5.0, 8.0, 5.0), 8.0,
                    StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                        Button::new().background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("+明细", pal.text_acc)).on_click(context.message(AppMsg::AddItemRow)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+分部", pal.text_pri)).on_click(context.message(AppMsg::AddGroupRow)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("←升级", pal.text_pri)).on_click(context.message(AppMsg::PromoteLevel)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("→降级", pal.text_pri)).on_click(context.message(AppMsg::DemoteLevel)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("↑上移", pal.text_pri)).on_click(context.message(AppMsg::MoveRowUp)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("↓下移", pal.text_pri)).on_click(context.message(AppMsg::MoveRowDown)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("复制", pal.text_pri)).on_click(context.message(AppMsg::DuplicateSelectedRow)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("删除", pal.text_pri)).on_click(context.message(AppMsg::DeleteSelectedRow)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("展开", pal.text_pri)).on_click(context.message(AppMsg::ExpandAllGroups(true))),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("收起", pal.text_pri)).on_click(context.message(AppMsg::ExpandAllGroups(false))),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt(if self.focus_only { "全景" } else { "仅分支" }, pal.text_pri)).on_click(context.message(AppMsg::ToggleFocusOnly)),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("[注释]", pal.text_acc)).on_click(context.message(AppMsg::AppendFormulaToken("[注释]"))),
                        Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("()", pal.text_acc)).on_click(context.message(AppMsg::AppendFormulaToken("()"))),
                    )),
                ).grid_row(0);

                let sel_code = self.selected_row_idx.and_then(|i| evals.get(i)).map(|e| e.tree_code.as_str()).unwrap_or("--");
                let fx_bar = round_card(
                    pal.surface_bg, pal.border, Thickness::new(8.0, 4.0, 8.0, 4.0), 8.0,
                    Grid::new().columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto, GridLength::Auto]).column_spacing(8.0).children((
                        TextBlock::new().text(format!("fx  [{sel_code}]")).foreground(fg_acc.clone()).font_size(12.5).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                        TextBox::new()
                            .placeholder_text(if self.selected_is_group() { "当前为分组汇总行" } else { "长公式编辑栏（支持 [中文注释]、5%、SIND(角度)、PRISMOID(...)、引用代码）" })
                            .text(if self.selected_is_group() { "" } else { self.draft.formula.as_str() })
                            .on_text_changed(context.callback(msg_edit_formula))
                            .grid_column(1),
                        StackPanel::new().orientation(Orientation::Horizontal).spacing(2.0).grid_column(2).children((
                            Button::new().padding(Thickness::new(6.0, 3.0, 6.0, 3.0)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("m²", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("m²"))),
                            Button::new().padding(Thickness::new(6.0, 3.0, 6.0, 3.0)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("m³", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("m³"))),
                            Button::new().padding(Thickness::new(6.0, 3.0, 6.0, 3.0)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("m", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("m"))),
                            Button::new().padding(Thickness::new(6.0, 3.0, 6.0, 3.0)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("kg", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("kg"))),
                            Button::new().padding(Thickness::new(6.0, 3.0, 6.0, 3.0)).background(Brush::Solid(pal.btn_bg)).content(btn_txt("个", pal.text_pri)).on_click(context.message(AppMsg::SetEditUnitQuick("个"))),
                        )),
                        TextBlock::new().text(self.fx_status_text()).foreground(fg_acc.clone()).font_size(12.5).vertical_alignment(VerticalAlignment::Center).grid_column(3),
                    )),
                ).grid_row(1);

                // 严格 7 列对齐表头
                let list_header = Grid::new().grid_row(2).children((
                    Border::new().background(Brush::Solid(pal.header_bg)).border_brush(Brush::Solid(pal.border)).border_thickness(Thickness::uniform(1.0)),
                    Grid::new().columns(table_cols()).children((
                        flat_cell(0, "编号", pal.text_acc, HorizontalAlignment::Left),
                        flat_cell(1, "项目名称", pal.text_acc, HorizontalAlignment::Left),
                        flat_cell(2, "计算公式", pal.text_acc, HorizontalAlignment::Left),
                        flat_cell(3, "单位", pal.text_acc, HorizontalAlignment::Center),
                        flat_cell(4, "工程量", pal.text_acc, HorizontalAlignment::Right),
                        flat_cell(5, "引用代码", pal.text_acc, HorizontalAlignment::Center),
                        flat_cell(6, "备注", pal.text_acc, HorizontalAlignment::Left),
                    )),
                ));

                let mut row_views: Vec<View> = Vec::new();
                for (idx, (row, ev)) in self.doc.rows.iter().zip(evals.iter()).enumerate() {
                    if !ev.visible { continue; }
                    if let Some(ref rng) = focus_range { if !rng.contains(&idx) { continue; } }
                    let is_sel = self.selected_row_idx == Some(idx);
                    let indent = "   ".repeat(row.level as usize);

                    if row.kind == RowKind::Group {
                        let bg = if is_sel { pal.row_sel } else { match row.level { 0 => pal.grp0_bg, 1 => pal.grp1_bg, _ => pal.grp2_bg } };
                        let arrow = if row.collapsed { "▶" } else { "▼" };
                        let (xj_formula, u_txt, q_txt) = if let Some((v, ref u)) = ev.single_unit_sum {
                            (format!("XJ[{v:.3}][小计]"), u.clone(), format!("{v:.3}"))
                        } else if !ev.group_totals.is_empty() {
                            let s = ev.group_totals.iter().map(|(u, v)| format!("{v:.2}{u}")).collect::<Vec<_>>().join(" | ");
                            (format!("小计: {s}"), String::new(), String::new())
                        } else {
                            ("XJ[0][小计]".into(), String::new(), String::new())
                        };

                        let col0 = Grid::new().grid_column(0).columns([GridLength::Pixel(24.0), GridLength::Star(1.0)]).children((
                            Button::new().padding(Thickness::uniform(0.0)).horizontal_alignment(HorizontalAlignment::Stretch).background(Brush::Solid(Color::transparent())).content(btn_txt(arrow, pal.text_acc)).on_click(context.message(AppMsg::ToggleGroupCollapse(idx))).grid_column(0),
                            TextBlock::new().text(ev.tree_code.as_str()).foreground(Brush::Solid(pal.text_acc)).font_size(12.0).horizontal_alignment(HorizontalAlignment::Left).vertical_alignment(VerticalAlignment::Center).grid_column(1),
                        ));

                        if is_sel {
                            let edit_grid = Grid::new().columns(table_cols()).children((
                                col0,
                                TextBox::new().text(self.draft.name.as_str()).on_text_changed(context.callback(msg_edit_name)).margin(Thickness::new(2.0, 2.0, 2.0, 2.0)).grid_column(1),
                                flat_cell(2, &xj_formula, pal.text_acc, HorizontalAlignment::Left),
                                flat_cell(3, &u_txt, pal.text_mut, HorizontalAlignment::Center),
                                flat_cell(4, &q_txt, pal.text_qty, HorizontalAlignment::Right),
                                flat_cell(5, "", pal.text_mut, HorizontalAlignment::Center),
                                TextBox::new().placeholder_text("备注").text(self.draft.note.as_str()).on_text_changed(context.callback(msg_edit_note)).margin(Thickness::new(2.0, 2.0, 2.0, 2.0)).grid_column(6),
                            ));
                            row_views.push(Grid::new().children((
                                Border::new().background(Brush::Solid(bg)),
                                Border::new().background(Brush::Solid(pal.sel_bar)).width(3.0).horizontal_alignment(HorizontalAlignment::Left),
                                edit_grid,
                                Border::new().background(Brush::Solid(pal.grid_line)).height(1.0).vertical_alignment(VerticalAlignment::Bottom),
                            )).into());
                        } else {
                            let ro_grid = Grid::new().columns(table_cols()).children((
                                col0,
                                flat_cell(1, &format!("{indent}{}", row.name), pal.text_pri, HorizontalAlignment::Left),
                                flat_cell(2, &xj_formula, pal.text_acc, HorizontalAlignment::Left),
                                flat_cell(3, &u_txt, pal.text_mut, HorizontalAlignment::Center),
                                flat_cell(4, &q_txt, pal.text_qty, HorizontalAlignment::Right),
                                flat_cell(5, "", pal.text_mut, HorizontalAlignment::Center),
                                flat_cell(6, row.note.as_str(), pal.text_mut, HorizontalAlignment::Left),
                            ));
                            row_views.push(instant_select_row(bg, false, pal.sel_bar, pal.grid_line, ro_grid, context.message(AppMsg::SelectRow(idx))).into());
                        }
                    } else {
                        let bg = if is_sel { pal.row_sel } else if idx % 2 == 0 { pal.row_even } else { pal.row_odd };
                        let qty_s = match &ev.subtotal { Ok(v) => format!("{v:.3}"), Err(_) => "错误".into() };

                        if is_sel {
                            let edit_grid = Grid::new().columns(table_cols()).children((
                                flat_cell(0, ev.tree_code.as_str(), pal.text_acc, HorizontalAlignment::Left),
                                TextBox::new().placeholder_text("项目名称").text(self.draft.name.as_str()).on_text_changed(context.callback(msg_edit_name)).margin(Thickness::new(2.0, 2.0, 2.0, 2.0)).grid_column(1),
                                TextBox::new().placeholder_text("计算公式").text(self.draft.formula.as_str()).on_text_changed(context.callback(msg_edit_formula)).margin(Thickness::new(2.0, 2.0, 2.0, 2.0)).grid_column(2),
                                TextBox::new().placeholder_text("单位").text(self.draft.unit.as_str()).on_text_changed(context.callback(msg_edit_unit)).margin(Thickness::new(2.0, 2.0, 2.0, 2.0)).grid_column(3),
                                flat_cell(4, &qty_s, pal.text_qty, HorizontalAlignment::Right),
                                TextBox::new().placeholder_text("代码").text(self.draft.var_name.as_str()).on_text_changed(context.callback(msg_edit_var_name)).margin(Thickness::new(2.0, 2.0, 2.0, 2.0)).grid_column(5),
                                TextBox::new().placeholder_text("备注").text(self.draft.note.as_str()).on_text_changed(context.callback(msg_edit_note)).margin(Thickness::new(2.0, 2.0, 2.0, 2.0)).grid_column(6),
                            ));
                            row_views.push(Grid::new().children((
                                Border::new().background(Brush::Solid(bg)),
                                Border::new().background(Brush::Solid(pal.sel_bar)).width(3.0).horizontal_alignment(HorizontalAlignment::Left),
                                edit_grid,
                                Border::new().background(Brush::Solid(pal.grid_line)).height(1.0).vertical_alignment(VerticalAlignment::Bottom),
                            )).into());
                        } else {
                            let ro_grid = Grid::new().columns(table_cols()).children((
                                flat_cell(0, ev.tree_code.as_str(), pal.text_mut, HorizontalAlignment::Left),
                                flat_cell(1, &format!("{indent}{}", row.name), pal.text_pri, HorizontalAlignment::Left),
                                flat_cell(2, row.formula.as_str(), pal.text_pri, HorizontalAlignment::Left),
                                flat_cell(3, row.unit.as_str(), pal.text_mut, HorizontalAlignment::Center),
                                flat_cell(4, &qty_s, pal.text_qty, HorizontalAlignment::Right),
                                flat_cell(5, row.var_name.as_str(), pal.text_acc, HorizontalAlignment::Center),
                                flat_cell(6, row.note.as_str(), pal.text_mut, HorizontalAlignment::Left),
                            ));
                            row_views.push(instant_select_row(bg, false, pal.sel_bar, pal.grid_line, ro_grid, context.message(AppMsg::SelectRow(idx))).into());
                        }
                    }
                }

                let table_body = Grid::new().grid_row(3).children((
                    Border::new().background(Brush::Solid(pal.surface_bg)).border_brush(Brush::Solid(pal.border)).border_thickness(Thickness::uniform(1.0)),
                    ScrollViewer::new().margin(Thickness::uniform(1.0)).content(StackPanel::new().spacing(0.0).children(row_views)),
                ));

                // 新增：可拖拽调整高度的「计算式拓展窗口」（完整显示超长算式并逐项拆解！）
                let (det_split_h, det_h) = if self.settings.show_detail_pane {
                    (8.0, self.settings.detail_height.clamp(86.0, 380.0))
                } else {
                    (0.0, 0.0)
                };

                let det_handle = if self.settings.show_detail_pane {
                    Border::new().background(Brush::Solid(handle_col(4))).height(3.0).corner_radius(CornerRadius::uniform(2.0)).margin(Thickness::new(80.0, 2.0, 80.0, 2.0)).grid_row(4)
                } else {
                    Border::new().grid_row(4)
                };

                let detail_pane: View = if self.settings.show_detail_pane {
                    let (header_info, body_view): (String, View) = if self.selected_is_group() {
                        let sum_txt = self.selected_row_idx.and_then(|i| evals.get(i)).map(|ev| {
                            if ev.group_totals.is_empty() { "暂无子项数据".into() }
                            else { ev.group_totals.iter().map(|(u, v)| format!("{u}: {v:.3}")).collect::<Vec<_>>().join("   |   ") }
                        }).unwrap_or_default();
                        (
                            format!("计算式拓展窗口  ·  当前分组 [{sel_code}] {}", self.draft.name),
                            TextBlock::new().text(format!("分部自动汇总：{sum_txt}\n（选中具体算量明细行后，此处会自动逐项拆解显示超长计算式的完整明细）")).foreground(fg_acc.clone()).font_size(12.5).into(),
                        )
                    } else {
                        let terms = split_formula_terms(&self.draft.formula);
                        let cleaned = formula::preprocess_formula(&self.draft.formula).unwrap_or_else(|e| format!("语法提示: {e}"));
                        let mut lines: Vec<View> = Vec::new();
                        for (ti, term) in terms.iter().enumerate() {
                            lines.push(
                                TextBlock::new()
                                    .text(format!("  {}.  {term}", ti + 1))
                                    .foreground(fg_pri.clone())
                                    .font_size(12.5)
                                    .into(),
                            );
                        }
                        if lines.is_empty() {
                            lines.push(TextBlock::new().text("  （当前计算式为空）").foreground(fg_mut.clone()).font_size(12.0).into());
                        }
                        lines.push(
                            TextBlock::new()
                                .text(format!("纯展开式：{cleaned}    {}", self.fx_status_text()))
                                .foreground(fg_acc.clone())
                                .font_size(12.0)
                                .margin(Thickness::new(0.0, 4.0, 0.0, 0.0))
                                .into(),
                        );
                        (
                            format!("计算式拓展窗口  ·  [{sel_code}] {}   {}   （共 {} 项拆解 · 拖动上边缘可调高度）", self.draft.name, self.fx_status_text(), terms.len()),
                            StackPanel::new().spacing(2.0).children(lines).into(),
                        )
                    };

                    round_stretch(
                        pal.toolbar_bg, pal.border, Thickness::new(10.0, 7.0, 10.0, 7.0), 8.0,
                        Grid::new().rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0)]).row_spacing(5.0).children((
                            Grid::new().columns([GridLength::Star(1.0), GridLength::Auto]).grid_row(0).children((
                                TextBlock::new().text(header_info).foreground(fg_acc.clone()).font_size(12.0).vertical_alignment(VerticalAlignment::Center).grid_column(0),
                                TextBlock::new().text(if self.draft.note.is_empty() { "备注：无".into() } else { format!("备注：{}", self.draft.note) }).foreground(fg_mut.clone()).font_size(11.5).grid_column(1),
                            )),
                            TextBox::new()
                                .placeholder_text(if self.selected_is_group() { "分组备注..." } else { "在此完整查看并编辑超长计算式..." })
                                .text(if self.selected_is_group() { self.draft.note.as_str() } else { self.draft.formula.as_str() })
                                .on_text_changed(context.callback(if self.selected_is_group() { msg_edit_note } else { msg_edit_formula }))
                                .grid_row(1),
                            ScrollViewer::new().grid_row(2).content(body_view),
                        )),
                    ).grid_row(5).into()
                } else {
                    Grid::new().grid_row(5).into()
                };

                Grid::new()
                    .rows([GridLength::Auto, GridLength::Auto, GridLength::Auto, GridLength::Star(1.0), GridLength::Pixel(det_split_h), GridLength::Pixel(det_h)])
                    .row_spacing(4.0)
                    .children((table_cmd_bar, fx_bar, list_header, table_body, det_handle, detail_pane))
            }

            WorkspaceTab::Cad => {
                if let Some(ref cad) = self.cad_doc {
                    let scale = self.cad_scale_len();
                    let cad_toolbar = round_card(
                        pal.toolbar_bg, pal.border, Thickness::new(8.0, 6.0, 8.0, 6.0), 8.0,
                        StackPanel::new().orientation(Orientation::Horizontal).spacing(5.0).children((
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("放大+", pal.text_pri)).on_click(context.message(AppMsg::CadZoom(1.35))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("缩小-", pal.text_pri)).on_click(context.message(AppMsg::CadZoom(0.74))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("全图", pal.text_pri)).on_click(context.message(AppMsg::CadResetView)),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("←", pal.text_pri)).on_click(context.message(AppMsg::CadPan(-0.18, 0.0))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("→", pal.text_pri)).on_click(context.message(AppMsg::CadPan(0.18, 0.0))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("↑", pal.text_pri)).on_click(context.message(AppMsg::CadPan(0.0, 0.18))),
                            Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("↓", pal.text_pri)).on_click(context.message(AppMsg::CadPan(0.0, -0.18))),
                            Button::new().background(Brush::Solid(if self.cad_mm_to_m { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt("mm→m", pal.text_acc)).on_click(context.message(AppMsg::SetCadUnitMmToM(true))),
                            Button::new().background(Brush::Solid(if !self.cad_mm_to_m { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt("原值m", pal.text_pri)).on_click(context.message(AppMsg::SetCadUnitMmToM(false))),
                        )),
                    ).grid_row(0);

                    let preview_view: View = if let Some(ref png) = self.cad_preview_path {
                        let uri = format!("file:///{}", png.to_string_lossy().replace('\\', "/"));
                        match Image::new().source(uri.as_str()) { Ok(img) => img.into(), Err(_) => TextBlock::new().text("预览图加载失败").foreground(fg_mut.clone()).into() }
                    } else { TextBlock::new().text("正在渲染图纸...").foreground(fg_mut.clone()).into() };

                    let canvas_box = round_stretch(Color::argb(255, 24, 28, 36), pal.border, Thickness::uniform(6.0), 8.0, Grid::new().children((preview_view,))).grid_column(0);

                    let mut extract_items: Vec<View> = Vec::new();
                    for (lname, stat) in &cad.layers {
                        let len_m = stat.total_length_raw * scale;
                        let vis_txt = if stat.visible { "显" } else { "隐" };
                        let mut layer_children: Vec<View> = vec![
                            Grid::new().columns([GridLength::Auto, GridLength::Star(1.0), GridLength::Auto]).column_spacing(6.0).children((
                                Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt(vis_txt, pal.text_pri)).on_click(context.message(AppMsg::ToggleCadLayer(lname.clone()))).grid_column(0),
                                TextBlock::new().text(format!("[{lname}] ({}图元) 总长 {len_m:.2}m", stat.entity_count)).foreground(fg_pri.clone()).font_size(12.0).grid_column(1),
                                Button::new().background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("+入表(长)", pal.text_acc)).on_click(context.message(AppMsg::ImportCadLayerLength(lname.clone()))).grid_column(2),
                            )).into(),
                        ];
                        for (ri, reg) in stat.closed_regions.iter().take(10).enumerate() {
                            let (a, p) = (reg.area_raw * scale * scale, reg.perimeter_raw * scale);
                            layer_children.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(4.0).children((
                                TextBlock::new().text(format!("闭合#{}: {a:.2}m² (周{p:.2}m)", ri + 1)).foreground(fg_acc.clone()).font_size(11.5),
                                Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+面积", pal.text_pri)).on_click(context.message(AppMsg::ImportCadClosedRegion(lname.clone(), ri, false))),
                                Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+装修3件", pal.text_pri)).on_click(context.message(AppMsg::ImportCadClosedRegion(lname.clone(), ri, true))),
                            )).into());
                        }
                        for (bname, &bcnt) in &stat.block_counts {
                            layer_children.push(StackPanel::new().orientation(Orientation::Horizontal).spacing(6.0).children((
                                TextBlock::new().text(format!("图块 [{bname}] × {bcnt}")).foreground(fg_mut.clone()).font_size(11.5),
                                Button::new().background(Brush::Solid(pal.btn_bg)).content(btn_txt("+入表", pal.text_pri)).on_click(context.message(AppMsg::ImportCadBlockCount(lname.clone(), bname.clone()))),
                            )).into());
                        }
                        extract_items.push(round_card(pal.surface_bg, pal.border, Thickness::uniform(6.0), 6.0, StackPanel::new().spacing(4.0).children(layer_children)).into());
                    }

                    let extract_panel = round_stretch(pal.sidebar_bg, pal.border, Thickness::uniform(6.0), 8.0, Grid::new().children((ScrollViewer::new().content(StackPanel::new().spacing(5.0).children(extract_items)),))).grid_column(1);
                    Grid::new().rows([GridLength::Auto, GridLength::Star(1.0)]).row_spacing(6.0).children((
                        cad_toolbar,
                        Grid::new().columns([GridLength::Star(1.3), GridLength::Star(1.0)]).column_spacing(6.0).grid_row(1).children((canvas_box, extract_panel)),
                    ))
                } else {
                    round_card(pal.surface_bg, pal.border, Thickness::uniform(28.0), 8.0, StackPanel::new().spacing(10.0).children((
                        TextBlock::new().text("CAD DWG / DXF 图纸取量工作台").foreground(fg_pri.clone()).font_size(16.0),
                        TextBlock::new().text("点击下方按钮导入 .dxf 或 AutoCAD/天正 .dwg 图纸。\n提取的线段长度、闭合面积和图块数量会直接插入到树状计算表的当前位置。").foreground(fg_mut.clone()),
                        Button::new().background(Brush::Solid(pal.btn_active_bg)).content(btn_txt("选择并导入 DWG / DXF 图纸", pal.text_acc)).on_click(context.message(AppMsg::PickImportCad)),
                    )))
                }
            }
        }.grid_column(2);

        // 4. 右侧：参数化公式向导
        let wizard_panel: View = if self.settings.show_wizard {
            let kinds = WizardKind::all();
            let tpl_grid = Grid::new()
                .columns([GridLength::Star(1.0), GridLength::Star(1.0)])
                .rows([GridLength::Auto, GridLength::Auto, GridLength::Auto])
                .column_spacing(5.0).row_spacing(5.0)
                .children((
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).background(Brush::Solid(if self.wizard_kind == kinds[0] { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt(kinds[0].title(), if self.wizard_kind == kinds[0] { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[0]))).grid_row(0).grid_column(0),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).background(Brush::Solid(if self.wizard_kind == kinds[1] { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt(kinds[1].title(), if self.wizard_kind == kinds[1] { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[1]))).grid_row(0).grid_column(1),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).background(Brush::Solid(if self.wizard_kind == kinds[2] { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt(kinds[2].title(), if self.wizard_kind == kinds[2] { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[2]))).grid_row(1).grid_column(0),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).background(Brush::Solid(if self.wizard_kind == kinds[3] { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt(kinds[3].title(), if self.wizard_kind == kinds[3] { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[3]))).grid_row(1).grid_column(1),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).background(Brush::Solid(if self.wizard_kind == kinds[4] { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt(kinds[4].title(), if self.wizard_kind == kinds[4] { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[4]))).grid_row(2).grid_column(0),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).background(Brush::Solid(if self.wizard_kind == kinds[5] { pal.btn_active_bg } else { pal.btn_bg })).content(btn_txt(kinds[5].title(), if self.wizard_kind == kinds[5] { pal.text_acc } else { pal.text_pri })).on_click(context.message(AppMsg::SelectWizard(kinds[5]))).grid_row(2).grid_column(1),
                ));
            let fields = self.wizard_kind.fields();

            round_stretch(
                pal.sidebar_bg, pal.border, Thickness::uniform(10.0), 8.0,
                Grid::new().rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0), GridLength::Auto]).row_spacing(8.0).children((
                    StackPanel::new().spacing(5.0).grid_row(0).children((
                        TextBlock::new().text("参数化公式向导").foreground(fg_pri.clone()).font_size(13.0),
                        tpl_grid,
                    )),
                    StackPanel::new().spacing(5.0).grid_row(1).children((
                        TextBlock::new().text(fields[0].0).foreground(fg_mut.clone()).font_size(11.5),
                        TextBox::new().text(self.wizard_vals[0].as_str()).on_text_changed(context.callback(msg_wiz0)),
                        TextBlock::new().text(fields[1].0).foreground(fg_mut.clone()).font_size(11.5),
                        TextBox::new().text(self.wizard_vals[1].as_str()).on_text_changed(context.callback(msg_wiz1)),
                        TextBlock::new().text(fields[2].0).foreground(fg_mut.clone()).font_size(11.5),
                        TextBox::new().text(self.wizard_vals[2].as_str()).on_text_changed(context.callback(msg_wiz2)),
                        TextBlock::new().text(fields[3].0).foreground(fg_mut.clone()).font_size(11.5),
                        TextBox::new().text(self.wizard_vals[3].as_str()).on_text_changed(context.callback(msg_wiz3)),
                        TextBlock::new().text(fields[4].0).foreground(fg_mut.clone()).font_size(11.5),
                        TextBox::new().text(self.wizard_vals[4].as_str()).on_text_changed(context.callback(msg_wiz4)),
                    )),
                    ScrollViewer::new().grid_row(2).content(TextBlock::new().text(self.wizard_preview.as_str()).foreground(fg_acc.clone()).font_size(11.5)),
                    Button::new().horizontal_alignment(HorizontalAlignment::Stretch).background(Brush::Solid(pal.btn_active_bg)).padding(Thickness::new(10.0, 8.0, 10.0, 8.0)).content(btn_txt("计算并加入计算表", pal.text_acc)).on_click(context.message(AppMsg::ApplyWizardToTree)).grid_row(3),
                )),
            ).grid_column(4).into()
        } else {
            Grid::new().grid_column(4).into()
        };

        let status_bar = round_card(
            pal.toolbar_bg, pal.border, Thickness::new(10.0, 5.0, 10.0, 5.0), 6.0,
            TextBlock::new().text(format!("全工程总汇总 -> {}   |   {}", self.cached_summary, self.status_text)).foreground(fg_mut).font_size(12.0),
        ).grid_row(3);

        let (r_split, r_w) = if self.settings.show_wizard { (8.0, self.settings.right_width) } else { (0.0, 0.0) };
        let mid_cols = [
            GridLength::Pixel(self.settings.left_width),
            GridLength::Pixel(8.0),
            GridLength::Star(1.0),
            GridLength::Pixel(r_split),
            GridLength::Pixel(r_w),
        ];

        let left_handle = Border::new().background(Brush::Solid(handle_col(1))).width(3.0).corner_radius(CornerRadius::uniform(2.0)).margin(Thickness::new(2.0, 36.0, 2.0, 36.0)).grid_column(1);
        let right_handle = if self.settings.show_wizard {
            Border::new().background(Brush::Solid(handle_col(2))).width(3.0).corner_radius(CornerRadius::uniform(2.0)).margin(Thickness::new(2.0, 36.0, 2.0, 36.0)).grid_column(3)
        } else {
            Border::new().grid_column(3)
        };

        let root_grid = Grid::new()
            .rows([GridLength::Auto, GridLength::Auto, GridLength::Star(1.0), GridLength::Auto])
            .row_spacing(6.0)
            .margin(Thickness::new(8.0, 6.0, 8.0, 6.0))
            .children((
                top_bar, settings_bar,
                Grid::new().columns(mid_cols).grid_row(2).children((sidebar, left_handle, center_workspace, right_handle, wizard_panel)),
                status_bar,
            ));

        let outer = Grid::new().children((Border::new().background(Brush::Solid(pal.canvas_bg)), root_grid));
        let title = format!("工程算盘 v{} - 树状计算书", env!("CARGO_PKG_VERSION"));
        context.window_frame(&title, outer)
    }
}

fn main() {
    App::run_component::<GcspApp>(()).unwrap();
}