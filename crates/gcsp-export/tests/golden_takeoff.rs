//! 金样端到端对照测试（评审步骤1+5+6）：DXF 进 → 几何识别 →
//! core 自动算量 / 房间围合求面 → 工程量出。
//! 两间房：外墙中心线 8×6m、内墙一道（中心线 5.76m）、墙厚 240、
//! 层高 3.0、一门 900×2100、一窗 1500×1500。
//! 理论墙体 = (33.76×3.0 − 0.9×2.1 − 1.5×1.5) × 0.24 = 23.3136 m³。
//! 理论房间净面积 = (8−0.24)(6−0.24) − 0.24×(6−0.24) ≈ 43.32 m²
//! （两间各 ≈21.66 m²），净周长合计 ≈ 2×2×(3.76+5.76) = 38.08 m，
//! 踢脚扣门宽合计 = 0.9 m（门只在左间下墙）。
//! DXF 以 mm 绘制双线墙（中心线两侧各偏移 120mm），门为弧+门扇、
//! 窗为三线簇，墙线在门窗处不断开（洞口靠公式扣减，避免双扣）。

use gcsp_cad::room_face::detect_room_faces;
use gcsp_cad::{CadDocument, GeoCandidate, GeoKind, detect_geometry_candidates, load_cad_file};
use gcsp_core::{
    AutoDoorWindowInput, AutoRoomInput, AutoTakeoffInput, AutoWallInput, DoorWindowKind,
    ProjectDoc, apply_auto_takeoff, evaluate_tree,
};

fn line(s: &mut String, layer: &str, x1: f64, y1: f64, x2: f64, y2: f64) {
    s.push_str(&format!(
        "  0\nLINE\n  8\n{layer}\n 10\n{x1}\n 20\n{y1}\n 11\n{x2}\n 21\n{y2}\n"
    ));
}

/// 双线墙：中心线 (x1,y1)-(x2,y2)，厚 t（mm），两边线各偏移 t/2。
fn wall(s: &mut String, x1: f64, y1: f64, x2: f64, y2: f64, t: f64) {
    let (dx, dy) = (x2 - x1, y2 - y1);
    let len = (dx * dx + dy * dy).sqrt();
    let (nx, ny) = (-dy / len * t / 2.0, dx / len * t / 2.0);
    line(s, "WALL", x1 + nx, y1 + ny, x2 + nx, y2 + ny);
    line(s, "WALL", x1 - nx, y1 - ny, x2 - nx, y2 - ny);
}

fn golden_dxf() -> String {
    let mut s = String::from(
        "  0\nSECTION\n  2\nHEADER\n  9\n$ACADVER\n  1\nAC1015\n  9\n$INSUNITS\n 70\n4\n  0\nENDSEC\n  0\nSECTION\n  2\nTABLES\n  0\nENDSEC\n  0\nSECTION\n  2\nBLOCKS\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n",
    );
    // 外墙中心线 8000×6000，墙厚 240
    wall(&mut s, 0.0, 0.0, 8000.0, 0.0, 240.0);
    wall(&mut s, 8000.0, 0.0, 8000.0, 6000.0, 240.0);
    wall(&mut s, 8000.0, 6000.0, 0.0, 6000.0, 240.0);
    wall(&mut s, 0.0, 6000.0, 0.0, 0.0, 240.0);
    // 内墙 x=4000，中心线长 5760（6000-240）
    wall(&mut s, 4000.0, 120.0, 4000.0, 5880.0, 240.0);
    // 门 M0921：下墙 x=1000..1900，门扇线 + 900 半径弧
    line(&mut s, "DOOR", 1000.0, 0.0, 1000.0, 900.0);
    s.push_str("  0\nARC\n  8\nDOOR\n 10\n1000.0\n 20\n0.0\n 40\n900.0\n 50\n0.0\n 51\n90.0\n");
    // 窗 C1515：上墙 x=5000..6500 三线簇（间距 60）
    for dy in [-60.0, 0.0, 60.0] {
        line(&mut s, "WINDOW", 5000.0, 6000.0 + dy, 6500.0, 6000.0 + dy);
    }
    s.push_str("  0\nENDSEC\n  0\nEOF\n");
    s
}

/// 载入金样 DXF 并做几何识别（两金样共用，临时文件按测试名区分防并行冲突）。
fn load_golden(tag: &str) -> (CadDocument, Vec<GeoCandidate>) {
    let path = std::env::temp_dir().join(format!("gcsp_golden_two_rooms_{tag}.dxf"));
    std::fs::write(&path, golden_dxf()).unwrap();
    let cad = load_cad_file(&path).expect("load golden dxf");
    let _ = std::fs::remove_file(&path);
    let cands = detect_geometry_candidates(&cad);
    for c in &cands {
        eprintln!(
            "cand {:?} conf={:.2} len={:.3} width={:.3} area={:.3} layer={} spec={:?}",
            c.kind, c.confidence, c.length_m, c.width_m, c.area_m2, c.layer, c.spec_code
        );
    }
    (cad, cands)
}

#[test]
fn golden_dxf_to_quantities() {
    let (_cad, cands) = load_golden("quantities");
    // 与 app 相同映射：默认勾选阈值 0.60；门窗规格宽/高/编号优先取
    // 候选的 spec_*（编号/门窗表解析），无规格时宽取几何长、高取占位
    // （门 2.1 / 窗 1.5，行备注待补参数由 core 明示口径另测）
    let mut input = AutoTakeoffInput::default();
    for c in cands.iter().filter(|c| c.confidence >= 0.60) {
        match c.kind {
            GeoKind::Wall => input.walls.push(AutoWallInput::new(c.length_m, c.width_m)),
            GeoKind::Door | GeoKind::Window => {
                let (kind, placeholder_h) = if c.kind == GeoKind::Door {
                    (DoorWindowKind::Door, 2.1)
                } else {
                    (DoorWindowKind::Window, 1.5)
                };
                let width_m = c
                    .spec_width_mm
                    .filter(|w| w.is_finite() && *w > 0.0)
                    .map(|w| w / 1000.0)
                    .unwrap_or(c.length_m);
                let height_m = c
                    .spec_height_mm
                    .filter(|h| h.is_finite() && *h > 0.0)
                    .map(|h| h / 1000.0)
                    .unwrap_or(placeholder_h);
                let mut dw = AutoDoorWindowInput::new(kind, width_m, height_m, 1);
                dw.spec_code = c.spec_code.clone();
                dw.layer = c.layer.clone();
                dw.source_label = c.label.clone();
                input.door_windows.push(dw);
            }
            GeoKind::Column => {}
        }
    }
    let centerline: f64 = input.walls.iter().map(|w| w.centerline_length_m).sum();
    eprintln!("wall centerline total = {centerline:.3} m (theory 33.76)");
    let mut doc = ProjectDoc::default();
    let out = apply_auto_takeoff(&mut doc, &input).expect("auto takeoff");
    eprintln!(
        "wall volume = {:.4} m3 (theory 23.3136), doors={} windows={}",
        out.wall_volume_m3, out.door_count, out.window_count
    );
    assert_eq!(out.door_count, 1, "门应 1 樘");
    assert_eq!(out.window_count, 1, "窗应 1 樘");
    // 中心线不得双倍（图层总长路径曾 +95%）；几何重叠段允许转角缺口偏差
    assert!(
        (centerline - 33.76).abs() < 0.01,
        "中心线 {centerline:.3} != 理论 33.76"
    );
    assert!(
        (out.wall_volume_m3 - 23.3136).abs() < 0.01,
        "墙体积 {:.4} != 理论 23.3136",
        out.wall_volume_m3
    );
}

#[test]
fn golden_room_faces_net_area_and_skirting_door_width() {
    let (cad, cands) = load_golden("rooms");
    // 与 app 相同勾选口径：墙/门候选置信度 ≥0.60
    let walls: Vec<GeoCandidate> = cands
        .iter()
        .filter(|c| c.kind == GeoKind::Wall && c.confidence >= 0.60)
        .cloned()
        .collect();
    let doors: Vec<GeoCandidate> = cands
        .iter()
        .filter(|c| c.kind == GeoKind::Door && c.confidence >= 0.60)
        .cloned()
        .collect();
    assert_eq!(doors.len(), 1, "门候选应 1 个");
    let rooms = detect_room_faces(&cad, &walls, &doors);
    for r in &rooms {
        eprintln!(
            "room {} net_area={:.3} net_perimeter={:.3} door_width={:.3}",
            r.name, r.net_area_m2, r.net_perimeter_m, r.door_width_total_m
        );
    }
    assert_eq!(rooms.len(), 2, "内墙应把外框分成 2 个房间: {rooms:?}");
    let net_area: f64 = rooms.iter().map(|r| r.net_area_m2).sum();
    let net_perimeter: f64 = rooms.iter().map(|r| r.net_perimeter_m).sum();
    let door_width: f64 = rooms.iter().map(|r| r.door_width_total_m).sum();
    eprintln!(
        "rooms net_area total = {net_area:.3} m2 (theory ~43.3), \
         net_perimeter total = {net_perimeter:.3} m (theory 38.08), \
         door width total = {door_width:.3} m (theory 0.9)"
    );
    // 净面积：中心线面扣半墙厚后的内边线口径，理论 43.32，允许 ±0.6
    assert!(
        (net_area - 43.3).abs() <= 0.6,
        "房间净面积合计 {net_area:.3} != 理论约 43.3±0.6"
    );
    for r in &rooms {
        assert!(
            (r.net_area_m2 - 21.66).abs() <= 0.6,
            "单间净面积 {:.3} != 理论约 21.66±0.6",
            r.net_area_m2
        );
    }
    // 踢脚扣门宽：门只在左间，合计恰 0.9m（右间不扣）
    assert!(
        (door_width - 0.9).abs() < 0.01,
        "踢脚扣门宽合计 {door_width:.3} != 理论 0.9"
    );
    assert!(
        (net_perimeter - 38.08).abs() <= 1.2,
        "净周长合计 {net_perimeter:.3} != 理论约 38.08"
    );

    // 房间面喂 core 自动算量：地面合计 = 净面积合计（m²），
    // 踢脚合计 = (净周长合计 − 扣门宽 0.9) × 踢脚高 0.1（m²）
    let mut input = AutoTakeoffInput::default();
    for r in &rooms {
        let mut room = AutoRoomInput::new(r.name.clone(), r.net_area_m2, r.net_perimeter_m);
        room.door_width_total_m = r.door_width_total_m;
        input.rooms.push(room);
    }
    let mut doc = ProjectDoc::default();
    doc.rows.clear();
    apply_auto_takeoff(&mut doc, &input).expect("room auto takeoff");
    let evals = evaluate_tree(&doc);
    let sum_rows = |suffix: &str| -> f64 {
        doc.rows
            .iter()
            .zip(&evals)
            .filter(|(row, _)| row.unit == "m²" && row.name.ends_with(suffix))
            .map(|(_, e)| e.subtotal.clone().expect("房间行公式应可求值"))
            .sum()
    };
    let floor_total = sum_rows("地面");
    let skirting_total = sum_rows("踢脚线");
    assert!(
        (floor_total - net_area).abs() < 0.01,
        "地面合计 {floor_total:.3} != 净面积合计 {net_area:.3}"
    );
    assert!(
        (skirting_total - (net_perimeter - 0.9) * 0.1).abs() < 0.01,
        "踢脚合计 {skirting_total:.3} != (净周长 {net_perimeter:.3} − 门宽 0.9)×0.1"
    );
}
