use dxf::entities::EntityType;
use dxf::Drawing;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum CadPrimitive {
    Line { layer: String, x1: f64, y1: f64, x2: f64, y2: f64, color_idx: i16 },
    Polyline { layer: String, pts: Vec<(f64, f64)>, closed: bool, color_idx: i16 },
    Circle { layer: String, cx: f64, cy: f64, r: f64, color_idx: i16 },
    Arc { layer: String, cx: f64, cy: f64, r: f64, start_deg: f64, end_deg: f64, color_idx: i16 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClosedRegionItem {
    pub layer: String,
    pub area_raw: f64,
    pub perimeter_raw: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
pub enum LayerSemantic {
    #[default]
    Quantifiable,     // 可计量几何/图块
    NonQuantifiable,  // 文字/标注/尺寸/辅助线（默认不参与算量）
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct LayerStat {
    pub layer_name: String,
    pub entity_count: usize,
    pub text_count: usize,
    pub total_length_raw: f64,
    pub closed_regions: Vec<ClosedRegionItem>,
    pub block_counts: BTreeMap<String, usize>,
    pub visible: bool,
    #[serde(default)]
    pub semantic: LayerSemantic,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ImportDiagnostics {
    pub geometry_count: usize,
    pub closed_count: usize,
    pub block_count: usize,
    pub text_count: usize,
    pub ignored_layer_count: usize,
    pub unsupported_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CadDocument {
    pub display_name: String,
    pub source_sha256: String,
    pub primitives: Vec<CadPrimitive>,
    pub layers: BTreeMap<String, LayerStat>,
    pub bounds: (f64, f64, f64, f64),
    pub raw_entity_count: usize,
    pub diagnostics: ImportDiagnostics,
    pub note: String,
}

impl CadDocument {
    pub fn to_json(&self) -> Result<String, String> {
        serde_json::to_string(self).map_err(|e| format!("序列化图纸失败: {e}"))
    }
    pub fn from_json(s: &str) -> Result<Self, String> {
        serde_json::from_str(s).map_err(|e| format!("恢复图纸失败: {e}"))
    }
}

fn classify_layer_semantic(layer_name: &str, text_count: usize, geom_len: f64, block_cnt: usize) -> LayerSemantic {
    let up = layer_name.to_ascii_uppercase();
    let is_noise_name = ["NOTE", "TEXT", "TXT", "DIM", "ANNO", "AXIS", "TITLE", "FRAME", "HATCH", "DEFPOINTS"]
        .iter().any(|k| up.contains(k))
        || ["文字", "标注", "尺寸", "说明", "图框", "轴号", "填充", "辅助"].iter().any(|k| layer_name.contains(k));
    if is_noise_name || (text_count > 0 && geom_len < 1e-4 && block_cnt == 0) {
        LayerSemantic::NonQuantifiable
    } else {
        LayerSemantic::Quantifiable
    }
}

fn compute_file_sha256(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => {
            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            format!("{:x}", hasher.finalize())[..16].to_string()
        }
        Err(_) => "unknown".into(),
    }
}

fn find_oda_converter() -> Option<PathBuf> {
    for base in [r"C:\Program Files\ODA", r"C:\Program Files (x86)\ODA"] {
        if let Ok(entries) = std::fs::read_dir(Path::new(base)) {
            for entry in entries.flatten() {
                let exe = entry.path().join("ODAFileConverter.exe");
                if exe.exists() { return Some(exe); }
            }
        }
    }
    None
}

fn find_accoreconsole() -> Option<PathBuf> {
    if let Ok(entries) = std::fs::read_dir(Path::new(r"C:\Program Files\Autodesk")) {
        let mut cands = Vec::new();
        for entry in entries.flatten() {
            let exe = entry.path().join("accoreconsole.exe");
            if exe.exists() { cands.push(exe); }
        }
        cands.sort();
        return cands.pop();
    }
    None
}

pub fn convert_dwg_to_temp_dxf(dwg_path: &Path) -> Result<(PathBuf, String), String> {
    let temp_dir = std::env::temp_dir().join("squirrel_qty_cad");
    std::fs::create_dir_all(&temp_dir).map_err(|e| format!("创建临时目录失败: {e}"))?;
    let stem = dwg_path.file_stem().and_then(|s| s.to_str()).unwrap_or("drawing");
    let out_dxf = temp_dir.join(format!("{stem}_converted.dxf"));
    let _ = std::fs::remove_file(&out_dxf);

    if let Some(oda_exe) = find_oda_converter() {
        let in_dir = temp_dir.join("oda_in");
        let _ = std::fs::remove_dir_all(&in_dir);
        std::fs::create_dir_all(&in_dir).ok();
        let copy_dwg = in_dir.join(dwg_path.file_name().unwrap_or_default());
        if std::fs::copy(dwg_path, &copy_dwg).is_ok() {
            let status = Command::new(&oda_exe).arg(&in_dir).arg(&temp_dir).arg("ACAD2018").arg("DXF").arg("0").arg("1").status();
            let oda_out = temp_dir.join(format!("{stem}.dxf"));
            if status.map(|s| s.success()).unwrap_or(false) && oda_out.exists() {
                let _ = std::fs::rename(&oda_out, &out_dxf);
                if out_dxf.exists() { return Ok((out_dxf, "通过 ODA 转换 DWG 成功".into())); }
            }
        }
    }

    let dwg_esc = dwg_path.to_string_lossy().replace('\'', "''");
    let dxf_esc = out_dxf.to_string_lossy().replace('\'', "''");
    let ps_script = format!(
        r#"$ErrorActionPreference = 'Stop'
$acad = $null
try {{ $acad = [Runtime.InteropServices.Marshal]::GetActiveObject('AutoCAD.Application') }} catch {{}}
if (-not $acad) {{ $acad = New-Object -ComObject AutoCAD.Application }}
$doc = $acad.Documents.Open('{dwg_esc}', $true)
$doc.SaveAs('{dxf_esc}', 61)
$doc.Close($false)
"#
    );
    if let Ok(out) = Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &ps_script]).output() {
        if out.status.success() && out_dxf.exists() {
            return Ok((out_dxf, "通过本机 AutoCAD COM 转换 DWG 成功".into()));
        }
    }

    if let Some(console_exe) = find_accoreconsole() {
        let scr_path = temp_dir.join("export_dxf.scr");
        let scr_content = format!("._SAVEAS\nDXF\n16\n\"{}\"\n._QUIT\n_Y\n", out_dxf.display());
        if std::fs::write(&scr_path, scr_content).is_ok() {
            let _ = Command::new(&console_exe).args(["/i", &dwg_path.to_string_lossy(), "/s", &scr_path.to_string_lossy(), "/l", "zh-CN"]).output();
            if out_dxf.exists() { return Ok((out_dxf, "通过 AutoCAD Core Console 转换 DWG 成功".into())); }
        }
    }

    Err("未能自动转换此 .dwg：请在天正/AutoCAD中打开该图纸，输入 LCZH 导出 T3/DXF(.dxf) 后再导入本软件！".into())
}

pub fn load_cad_file(path: &Path) -> Result<CadDocument, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let display_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("drawing").to_string();
    let sha = compute_file_sha256(path);

    let (dxf_path, note) = if ext == "dwg" {
        convert_dwg_to_temp_dxf(path)?
    } else if ext == "dxf" {
        (path.to_path_buf(), "标准 DXF 图纸".into())
    } else {
        return Err("仅支持导入 .dwg 或 .dxf 格式图纸".into());
    };

    let drawing = Drawing::load_file(&dxf_path)
        .map_err(|e| format!("DXF 解析失败（建议在 AutoCAD 中另存为 2013/2018 DXF）: {e}"))?;

    let mut primitives = Vec::new();
    let mut layers: BTreeMap<String, LayerStat> = BTreeMap::new();
    let mut diag = ImportDiagnostics::default();
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);

    let mut expand_pt = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() { min_x = min_x.min(x); min_y = min_y.min(y); max_x = max_x.max(x); max_y = max_y.max(y); }
    };

    let mut raw_count = 0usize;
    for entity in drawing.entities() {
        raw_count += 1;
        let layer_name = if entity.common.layer.trim().is_empty() { "0".to_string() } else { entity.common.layer.clone() };
        let color_idx = entity.common.color.index().unwrap_or(7) as i16;
        let stat = layers.entry(layer_name.clone()).or_insert_with(|| LayerStat { layer_name: layer_name.clone(), visible: true, ..Default::default() });
        stat.entity_count += 1;

        match &entity.specific {
            EntityType::Line(line) => {
                diag.geometry_count += 1;
                stat.total_length_raw += ((line.p2.x - line.p1.x).powi(2) + (line.p2.y - line.p1.y).powi(2)).sqrt();
                expand_pt(line.p1.x, line.p1.y); expand_pt(line.p2.x, line.p2.y);
                primitives.push(CadPrimitive::Line { layer: layer_name, x1: line.p1.x, y1: line.p1.y, x2: line.p2.x, y2: line.p2.y, color_idx });
            }
            EntityType::LwPolyline(poly) => {
                diag.geometry_count += 1;
                let pts: Vec<(f64, f64)> = poly.vertices.iter().map(|v| (v.x, v.y)).collect();
                if pts.len() >= 2 {
                    for &(x, y) in &pts { expand_pt(x, y); }
                    let closed = poly.is_closed();
                    let (peri, area) = calc_poly_metrics(&pts, closed);
                    stat.total_length_raw += peri;
                    if closed && area > 1e-6 {
                        diag.closed_count += 1;
                        stat.closed_regions.push(ClosedRegionItem { layer: layer_name.clone(), area_raw: area, perimeter_raw: peri });
                    }
                    primitives.push(CadPrimitive::Polyline { layer: layer_name, pts, closed, color_idx });
                }
            }
            EntityType::Polyline(poly) => {
                diag.geometry_count += 1;
                let pts: Vec<(f64, f64)> = poly.vertices().map(|v| (v.location.x, v.location.y)).collect();
                if pts.len() >= 2 {
                    for &(x, y) in &pts { expand_pt(x, y); }
                    let closed = poly.is_closed();
                    let (peri, area) = calc_poly_metrics(&pts, closed);
                    stat.total_length_raw += peri;
                    if closed && area > 1e-6 {
                        diag.closed_count += 1;
                        stat.closed_regions.push(ClosedRegionItem { layer: layer_name.clone(), area_raw: area, perimeter_raw: peri });
                    }
                    primitives.push(CadPrimitive::Polyline { layer: layer_name, pts, closed, color_idx });
                }
            }
            EntityType::Circle(c) => {
                diag.geometry_count += 1; diag.closed_count += 1;
                expand_pt(c.center.x - c.radius, c.center.y - c.radius); expand_pt(c.center.x + c.radius, c.center.y + c.radius);
                let peri = 2.0 * std::f64::consts::PI * c.radius;
                let area = std::f64::consts::PI * c.radius * c.radius;
                stat.total_length_raw += peri;
                stat.closed_regions.push(ClosedRegionItem { layer: layer_name.clone(), area_raw: area, perimeter_raw: peri });
                primitives.push(CadPrimitive::Circle { layer: layer_name, cx: c.center.x, cy: c.center.y, r: c.radius, color_idx });
            }
            EntityType::Arc(a) => {
                diag.geometry_count += 1;
                expand_pt(a.center.x - a.radius, a.center.y - a.radius); expand_pt(a.center.x + a.radius, a.center.y + a.radius);
                let mut sweep = (a.end_angle - a.start_angle).rem_euclid(360.0);
                if sweep <= 0.0 { sweep = 360.0; }
                stat.total_length_raw += a.radius * sweep.to_radians();
                primitives.push(CadPrimitive::Arc { layer: layer_name, cx: a.center.x, cy: a.center.y, r: a.radius, start_deg: a.start_angle, end_deg: a.end_angle, color_idx });
            }
            EntityType::Insert(ins) => {
                diag.block_count += 1;
                expand_pt(ins.location.x, ins.location.y);
                *stat.block_counts.entry(ins.name.clone()).or_insert(0) += 1;
            }
            EntityType::Text(_) | EntityType::MText(_) => {
                diag.text_count += 1;
                stat.text_count += 1;
            }
            _ => { diag.unsupported_count += 1; }
        }
    }

    for stat in layers.values_mut() {
        let blk_sum: usize = stat.block_counts.values().sum();
        stat.semantic = classify_layer_semantic(&stat.layer_name, stat.text_count, stat.total_length_raw, blk_sum);
        if stat.semantic == LayerSemantic::NonQuantifiable { diag.ignored_layer_count += 1; }
    }

    if !min_x.is_finite() || !max_x.is_finite() || (max_x - min_x).abs() < 1e-6 {
        min_x = 0.0; min_y = 0.0; max_x = 1000.0; max_y = 1000.0;
    }

    let final_note = if primitives.is_empty() && raw_count > 0 {
        format!("{note}（提示：未识别出标准几何线，若含天正代理实体，请在天正执行 LCZH 转 T3 后导入）")
    } else { note };

    Ok(CadDocument {
        display_name, source_sha256: sha, primitives, layers,
        bounds: (min_x, min_y, max_x, max_y), raw_entity_count: raw_count, diagnostics: diag, note: final_note,
    })
}

/// 内置示例图纸（无需找 DXF，一键体验 导入 -> 取量 -> 持久化 -> 反向定位高亮 闭环！）
pub fn build_demo_drawing() -> CadDocument {
    let mut layers = BTreeMap::new();
    let primitives = vec![
        CadPrimitive::Polyline { layer: "ROOM".into(), pts: vec![(0.0, 0.0), (5400.0, 0.0), (5400.0, 4200.0), (0.0, 4200.0)], closed: true, color_idx: 4 },
        CadPrimitive::Polyline { layer: "ROOM".into(), pts: vec![(5400.0, 0.0), (9000.0, 0.0), (9000.0, 4200.0), (5400.0, 4200.0)], closed: true, color_idx: 4 },
        CadPrimitive::Line { layer: "WALL".into(), x1: 0.0, y1: 0.0, x2: 9000.0, y2: 0.0, color_idx: 7 },
        CadPrimitive::Line { layer: "WALL".into(), x1: 0.0, y1: 4200.0, x2: 9000.0, y2: 4200.0, color_idx: 7 },
        CadPrimitive::Line { layer: "WALL".into(), x1: 0.0, y1: 0.0, x2: 0.0, y2: 4200.0, color_idx: 7 },
        CadPrimitive::Line { layer: "WALL".into(), x1: 5400.0, y1: 0.0, x2: 5400.0, y2: 4200.0, color_idx: 7 },
        CadPrimitive::Line { layer: "WALL".into(), x1: 9000.0, y1: 0.0, x2: 9000.0, y2: 4200.0, color_idx: 7 },
        CadPrimitive::Circle { layer: "COLUMN".into(), cx: 1200.0, cy: 1200.0, r: 250.0, color_idx: 1 },
        CadPrimitive::Circle { layer: "COLUMN".into(), cx: 7800.0, cy: 3000.0, r: 250.0, color_idx: 1 },
    ];
    layers.insert("ROOM".into(), LayerStat {
        layer_name: "ROOM".into(), entity_count: 2, text_count: 0, total_length_raw: 34800.0,
        closed_regions: vec![
            ClosedRegionItem { layer: "ROOM".into(), area_raw: 5400.0 * 4200.0, perimeter_raw: 19200.0 },
            ClosedRegionItem { layer: "ROOM".into(), area_raw: 3600.0 * 4200.0, perimeter_raw: 15600.0 },
        ],
        block_counts: BTreeMap::new(), visible: true, semantic: LayerSemantic::Quantifiable,
    });
    layers.insert("WALL".into(), LayerStat {
        layer_name: "WALL".into(), entity_count: 5, text_count: 0, total_length_raw: 30600.0,
        closed_regions: Vec::new(), block_counts: BTreeMap::new(), visible: true, semantic: LayerSemantic::Quantifiable,
    });
    layers.insert("COLUMN".into(), LayerStat {
        layer_name: "COLUMN".into(), entity_count: 2, text_count: 0, total_length_raw: 3141.6,
        closed_regions: vec![
            ClosedRegionItem { layer: "COLUMN".into(), area_raw: 196349.5, perimeter_raw: 1570.8 },
            ClosedRegionItem { layer: "COLUMN".into(), area_raw: 196349.5, perimeter_raw: 1570.8 },
        ],
        block_counts: BTreeMap::new(), visible: true, semantic: LayerSemantic::Quantifiable,
    });
    let mut door_blk = BTreeMap::new();
    door_blk.insert("DOOR_900".into(), 2);
    layers.insert("DOOR".into(), LayerStat {
        layer_name: "DOOR".into(), entity_count: 2, text_count: 0, total_length_raw: 0.0,
        closed_regions: Vec::new(), block_counts: door_blk, visible: true, semantic: LayerSemantic::Quantifiable,
    });
    layers.insert("NOTE_文字说明".into(), LayerStat {
        layer_name: "NOTE_文字说明".into(), entity_count: 4, text_count: 4, total_length_raw: 0.0,
        closed_regions: Vec::new(), block_counts: BTreeMap::new(), visible: true, semantic: LayerSemantic::NonQuantifiable,
    });
    CadDocument {
        display_name: "内置示例-两室户型平面.dxf".into(),
        source_sha256: "demo-sample-v1".into(),
        primitives, layers,
        bounds: (0.0, 0.0, 9000.0, 4200.0),
        raw_entity_count: 15,
        diagnostics: ImportDiagnostics { geometry_count: 9, closed_count: 4, block_count: 2, text_count: 4, ignored_layer_count: 1, unsupported_count: 0 },
        note: "内置示例图纸（单位 mm）".into(),
    }
}

fn calc_poly_metrics(pts: &[(f64, f64)], closed: bool) -> (f64, f64) {
    let mut peri = 0.0;
    for w in pts.windows(2) { peri += ((w[1].0 - w[0].0).powi(2) + (w[1].1 - w[0].1).powi(2)).sqrt(); }
    let mut area = 0.0;
    if closed && pts.len() >= 3 {
        let first = pts[0]; let last = *pts.last().unwrap();
        peri += ((first.0 - last.0).powi(2) + (first.1 - last.1).powi(2)).sqrt();
        let mut s = 0.0;
        for i in 0..pts.len() { let j = (i + 1) % pts.len(); s += pts[i].0 * pts[j].1 - pts[j].0 * pts[i].1; }
        area = s.abs() * 0.5;
    }
    (peri, area)
}

fn aci_to_rgba(idx: i16) -> (u8, u8, u8) {
    match idx {
        1 => (240, 82, 82), 2 => (245, 210, 66), 3 => (78, 201, 110),
        4 => (78, 201, 214), 5 => (86, 156, 245), 6 => (214, 112, 214),
        8 | 9 => (145, 152, 165), _ => (220, 226, 236),
    }
}

pub fn render_cad_preview_png(
    doc: &CadDocument, out_png: &Path, width: u32, height: u32,
    zoom: f64, pan_x_frac: f64, pan_y_frac: f64, highlight_layer: Option<&str>,
) -> Result<(), String> {
    let mut pixmap = tiny_skia::Pixmap::new(width, height).ok_or("创建画布失败")?;
    pixmap.fill(tiny_skia::Color::from_rgba8(22, 26, 34, 255));

    let visible_layers: HashSet<&str> = doc.layers.iter().filter(|(_, l)| l.visible).map(|(k, _)| k.as_str()).collect();
    let (min_x, min_y, max_x, max_y) = doc.bounds;
    let span_x = (max_x - min_x).max(1.0);
    let span_y = (max_y - min_y).max(1.0);
    let pad = 32.0;
    let scale = ((width as f64 - 2.0 * pad) / span_x).min((height as f64 - 2.0 * pad) / span_y) * zoom.clamp(0.2, 25.0);
    let (cx_w, cy_w) = ((min_x + max_x) * 0.5 + pan_x_frac * span_x, (min_y + max_y) * 0.5 + pan_y_frac * span_y);
    let (cx_s, cy_s) = (width as f64 * 0.5, height as f64 * 0.5);
    let to_s = |wx: f64, wy: f64| -> (f32, f32) { ((cx_s + (wx - cx_w) * scale) as f32, (cy_s - (wy - cy_w) * scale) as f32) };

    for prim in &doc.primitives {
        let (layer, color_idx) = match prim {
            CadPrimitive::Line { layer, color_idx, .. } | CadPrimitive::Polyline { layer, color_idx, .. }
            | CadPrimitive::Circle { layer, color_idx, .. } | CadPrimitive::Arc { layer, color_idx, .. } => (layer.as_str(), *color_idx),
        };
        if !visible_layers.contains(layer) { continue; }
        let is_hl = highlight_layer == Some(layer);
        let (r, g, b, alpha, w) = if is_hl {
            (251, 191, 36, 255, 3.6) // 琥珀金高亮所追溯图层
        } else if highlight_layer.is_some() {
            let (r0, g0, b0) = aci_to_rgba(color_idx);
            (r0, g0, b0, 95, 1.0)
        } else {
            let (r0, g0, b0) = aci_to_rgba(color_idx);
            (r0, g0, b0, 235, 1.35)
        };
        let mut paint = tiny_skia::Paint::default();
        paint.set_color(tiny_skia::Color::from_rgba8(r, g, b, alpha));
        paint.anti_alias = true;
        let stroke = tiny_skia::Stroke { width: w, ..Default::default() };

        let mut pb = tiny_skia::PathBuilder::new();
        match prim {
            CadPrimitive::Line { x1, y1, x2, y2, .. } => { let p1 = to_s(*x1, *y1); let p2 = to_s(*x2, *y2); pb.move_to(p1.0, p1.1); pb.line_to(p2.0, p2.1); }
            CadPrimitive::Polyline { pts, closed, .. } => {
                if let Some((x0, y0)) = pts.first() {
                    let p0 = to_s(*x0, *y0); pb.move_to(p0.0, p0.1);
                    for &(x, y) in pts.iter().skip(1) { let p = to_s(x, y); pb.line_to(p.0, p.1); }
                    if *closed { pb.close(); }
                }
            }
            CadPrimitive::Circle { cx, cy, r, .. } => {
                for i in 0..=36 {
                    let ang = (i as f64) * 2.0 * std::f64::consts::PI / 36.0;
                    let p = to_s(cx + r * ang.cos(), cy + r * ang.sin());
                    if i == 0 { pb.move_to(p.0, p.1); } else { pb.line_to(p.0, p.1); }
                }
                pb.close();
            }
            CadPrimitive::Arc { cx, cy, r, start_deg, end_deg, .. } => {
                let mut sweep = (end_deg - start_deg).rem_euclid(360.0);
                if sweep <= 0.0 { sweep = 360.0; }
                for i in 0..=24 {
                    let ang = (start_deg + sweep * (i as f64) / 24.0).to_radians();
                    let p = to_s(cx + r * ang.cos(), cy + r * ang.sin());
                    if i == 0 { pb.move_to(p.0, p.1); } else { pb.line_to(p.0, p.1); }
                }
            }
        }
        if let Some(path) = pb.finish() { pixmap.stroke_path(&path, &paint, &stroke, tiny_skia::Transform::identity(), None); }
    }
    pixmap.save_png(out_png).map_err(|e| format!("保存图纸预览图失败: {e}"))?;
    Ok(())
}