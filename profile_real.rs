use gcsp_cad::room_face::detect_room_faces;
use gcsp_cad::sheet_scope::*;
use gcsp_cad::*;
use gcsp_core::*;
use std::time::Instant;
fn main() {
    let path = std::env::args().nth(1).unwrap();
    // beta.27: 第二参数 scoped 跳过整图 detect/render/求面（慢），
    // 只跑分幅+层高解析+前 3 幅平面图算量验证
    let scoped_only = std::env::args().nth(2).as_deref() == Some("scoped");
    let t = Instant::now();
    let doc = load_cad_file(std::path::Path::new(&path)).unwrap();
    println!(
        "load {:?} prims={} layers={} blocks={} texts={} bounds={:?} scale={}",
        t.elapsed(),
        doc.primitives.len(),
        doc.layers.len(),
        doc.block_instances.len(),
        doc.text_items.len(),
        doc.bounds,
        doc.scale
    );
    let t = Instant::now();
    let scopes = detect_sheet_frames(&doc);
    println!("sheets {:?} n={}", t.elapsed(), scopes.len());
    for s in &scopes {
        let (k, why) = classify_sheet_kind(&doc, s);
        println!(" sheet {} {:?} {:?} {}", s.name, s.bounds, k, why);
    }
    // beta.27 层高表解析（整图文字，层高表常不在平面幅内）
    let storey_texts = storey_height_texts(&doc);
    let storey_entries = parse_storey_height_table(&storey_texts);
    println!(
        "storey texts={} entries={}",
        storey_texts.len(),
        storey_entries.len()
    );
    for e in &storey_entries {
        println!(
            " storey {} height={:?} elev={:?} derived={} src={}",
            e.floor_label(),
            e.height_m,
            e.elevation_m,
            e.height_derived_from_elevation,
            e.source_text
        );
    }
    for sc in &scopes {
        let scoped = filter_doc_to_scope(&doc, sc);
        let tie = count_tie_column_labels(&scoped.text_items, doc.scale);
        println!(
            " tie {} total={} {}",
            sc.name,
            tie.iter().map(|(_, l)| l.len()).sum::<usize>(),
            tie.iter()
                .map(|(c, l)| format!("{c}x{}", l.len()))
                .collect::<Vec<_>>()
                .join(" ")
        );
        let texts = storey_height_texts_in_scope(&doc, Some(sc));
        let entries = parse_storey_height_table(&texts);
        println!(
            " storey scope {} texts={} entries={} h6={:?} h11={:?} h18={:?}",
            sc.name,
            texts.len(),
            entries.len(),
            storey_height_for_floor(&entries, 6),
            storey_height_for_floor(&entries, 11),
            storey_height_for_floor(&entries, 18)
        );
    }
    for f in [1, 2, 5, 6, 11, 12, 18] {
        println!(
            " storey_height floor{f} = {:?}",
            storey_height_for_floor(&storey_entries, f)
        );
    }
    if !scoped_only {
        let t = Instant::now();
        let cands = detect_geometry_candidates(&doc);
        println!("detect whole {:?} n={}", t.elapsed(), cands.len());
        for k in [
            GeoKind::Wall,
            GeoKind::Column,
            GeoKind::Door,
            GeoKind::Window,
        ] {
            println!(
                " {:?} {} checked60 {}",
                k,
                cands.iter().filter(|c| c.kind == k).count(),
                cands
                    .iter()
                    .filter(|c| c.kind == k && c.confidence >= 0.6)
                    .count()
            );
        }
        let out = std::path::Path::new("/tmp/prof.png");
        for i in 0..3 {
            let t = Instant::now();
            let r = render_cad_preview_png(&doc, out, 960, 600, 1.0, 0.0, 0.0, None);
            println!("render960 #{i} {:?} {:?}", t.elapsed(), r);
        }
        let t = Instant::now();
        let regions = closed_region_refs(&doc);
        println!("closed {:?} n={}", t.elapsed(), regions.len());
        let walls: Vec<_> = cands
            .iter()
            .filter(|c| c.kind == GeoKind::Wall && c.confidence >= 0.6)
            .cloned()
            .collect();
        let doors: Vec<_> = cands
            .iter()
            .filter(|c| c.kind == GeoKind::Door && c.confidence >= 0.6)
            .cloned()
            .collect();
        let t = Instant::now();
        let rooms = detect_room_faces(&doc, &walls, &doors);
        println!(
            "rooms {:?} n={} area={:.2}",
            t.elapsed(),
            rooms.len(),
            rooms.iter().map(|r| r.net_area_m2).sum::<f64>()
        );
        for r in rooms.iter().take(30) {
            println!(
                " room {} {:.2} per {:.2}",
                r.name, r.net_area_m2, r.net_perimeter_m
            );
        }
        let t = Instant::now();
        let un = unclaimed_wall_primitives(&doc, &cands);
        println!("unclaimed {:?} n={}", t.elapsed(), un.len());
        let t = Instant::now();
        let j = doc.to_json().unwrap();
        println!("to_json {:?} MB={:.1}", t.elapsed(), j.len() as f64 / 1e6);
        if let Some(s) = scopes.first() {
            let t = Instant::now();
            let sd = filter_doc_to_scope(&doc, s);
            println!("filter {:?} prims={}", t.elapsed(), sd.primitives.len());
            let t = Instant::now();
            let c2 = detect_geometry_candidates(&sd);
            println!("detect scoped {:?} n={}", t.elapsed(), c2.len());
        }
    }
    for s in scopes
        .iter()
        .filter(|s| classify_sheet_kind(&doc, s).0 == SheetKind::Plan)
        .take(3)
    {
        let t = Instant::now();
        let sd = filter_doc_to_scope(&doc, s);
        println!(
            "PLAN {} filter {:?} prims={} texts={}",
            s.name,
            t.elapsed(),
            sd.primitives.len(),
            sd.text_items.len()
        );
        let t = Instant::now();
        let c = detect_geometry_candidates(&sd);
        println!(" detect {:?} n={}", t.elapsed(), c.len());
        for k in [
            GeoKind::Wall,
            GeoKind::Column,
            GeoKind::Door,
            GeoKind::Window,
        ] {
            println!(
                "  {:?} {} checked {}",
                k,
                c.iter().filter(|x| x.kind == k).count(),
                c.iter()
                    .filter(|x| x.kind == k
                        && (x.confidence >= 0.6
                            || (x.kind == GeoKind::Wall && x.confidence >= 0.5)))
                    .count()
            );
        }
        let sel: Vec<_> = c
            .iter()
            .filter(|x| {
                x.confidence >= 0.6
                    || (x.kind == GeoKind::Wall
                        && classify_layer_category(&x.layer) == ComponentCategory::Wall
                        && x.confidence >= 0.5)
            })
            .cloned()
            .collect();
        let walls: Vec<_> = sel
            .iter()
            .filter(|x| x.kind == GeoKind::Wall)
            .cloned()
            .collect();
        let opens: Vec<_> = sel
            .iter()
            .filter(|x| matches!(x.kind, GeoKind::Door | GeoKind::Window))
            .cloned()
            .collect();
        let cols: Vec<_> = sel
            .iter()
            .filter(|x| x.kind == GeoKind::Column)
            .cloned()
            .collect();
        println!(
            "  wall centerline sum {:.2} bythick {:?}",
            walls.iter().map(|w| w.length_m).sum::<f64>(),
            {
                let mut m = std::collections::BTreeMap::new();
                for w in &walls {
                    *m.entry((w.width_m * 1000.0).round() as i64).or_insert(0.0) += w.length_m;
                }
                m
            }
        );
        let t = Instant::now();
        let net = build_wall_network(&sd, &walls, &opens, &cols, 3.0);
        println!(
            "  network {:?} centerline={:.2} segs={} open_ded={:.3} col_ded={:.3} bythick={:?}",
            t.elapsed(),
            net.total_centerline_m,
            net.segments.len(),
            net.opening_deduction_m3,
            net.column_overlap_deduction_m3,
            net.by_thickness
        );
        println!(
            "  mounted_area_by_thick={:?} unmounted n={} area={:.3} kinds={:?}",
            net.mounted_opening_area_by_thickness,
            net.unmounted_openings.len(),
            net.unmounted_openings
                .iter()
                .map(|o| o.width_m * o.height_m)
                .sum::<f64>(),
            net.unmounted_openings
                .iter()
                .map(|o| o.kind_label.as_str())
                .collect::<Vec<_>>()
        );
        let t = Instant::now();
        let rooms = detect_room_faces(&sd, &walls, &opens);
        println!(
            "  rooms {:?} n={} area={:.2}",
            t.elapsed(),
            rooms.len(),
            rooms.iter().map(|r| r.net_area_m2).sum::<f64>()
        );
        for r in &rooms {
            println!(
                "   room {} {:.2} per {:.2} doorw {:.2}",
                r.name, r.net_area_m2, r.net_perimeter_m, r.door_width_total_m
            );
        }
        let mut input = AutoTakeoffInput::default();
        for seg in &net.segments {
            let mut w = AutoWallInput::new(seg.length_m, seg.thickness_m);
            w.opening_deduction_m3 = seg
                .openings
                .iter()
                .map(|o| o.width_m * o.height_m * seg.thickness_m)
                .sum();
            input.walls.push(w);
        }
        for x in &cols {
            input.columns.push(AutoColumnInput::new(x.area_m2, 1));
        }
        // beta.27 挂载回填：source_index 精确对应 opens 下标
        let mut mount_of: std::collections::HashMap<usize, Option<f64>> =
            std::collections::HashMap::new();
        for seg in &net.segments {
            for o in &seg.openings {
                if let Some(i) = o.source_index {
                    mount_of.insert(i, o.wall_thickness_m);
                }
            }
        }
        for o in &net.unmounted_openings {
            if let Some(i) = o.source_index {
                mount_of.insert(i, None);
            }
        }
        for (oi, x) in opens.iter().enumerate() {
            let kind = if x.kind == GeoKind::Door {
                DoorWindowKind::Door
            } else {
                DoorWindowKind::Window
            };
            let wm = x
                .spec_width_mm
                .map(|v| v / 1000.0)
                .filter(|v| *v > 0.0)
                .unwrap_or(x.length_m);
            let hm = x
                .spec_height_mm
                .map(|v| v / 1000.0)
                .filter(|v| *v > 0.0)
                .unwrap_or(if x.kind == GeoKind::Door { 2.1 } else { 1.5 });
            let mut dw = AutoDoorWindowInput::new(kind, wm, hm, 1);
            dw.spec_code = x.spec_code.clone();
            dw = match mount_of.get(&oi) {
                Some(Some(t)) => dw.with_mounted_wall_thickness(*t),
                Some(None) => dw.mark_unmounted(),
                None => dw,
            };
            input.door_windows.push(dw);
        }
        for r in &rooms {
            let mut room = AutoRoomInput::new(r.name.clone(), r.net_area_m2, r.net_perimeter_m);
            room.door_width_total_m = r.door_width_total_m;
            room.opening_area_m2 = r.opening_area_m2;
            input.rooms.push(room);
        }
        let coverage = gcsp_cad::check_room_coverage(&sd, &rooms, &walls);
        println!(
            "  coverage rooms={} net={:.2} est={:?} ratio={:?} basis={} warning={:?}",
            coverage.room_count,
            coverage.room_net_area_m2,
            coverage.estimated_building_area_m2,
            coverage.coverage_ratio,
            coverage.estimate_basis,
            coverage.warning
        );
        input.estimated_building_area_m2 = coverage.estimated_building_area_m2;
        let mut proj = ProjectDoc::default();
        let t = Instant::now();
        let out = apply_auto_takeoff(&mut proj, &input).unwrap();
        println!(
            "  takeoff {:?} wall_vol={:.3} doors={} windows={} items={} warnings={:?}",
            t.elapsed(),
            out.wall_volume_m3,
            out.door_count,
            out.window_count,
            out.item_count,
            out.warnings
        );
        let t = Instant::now();
        let un = unclaimed_wall_primitives(&sd, &c);
        println!("  unclaimed scoped {:?} n={}", t.elapsed(), un.len());
        if scoped_only {
            continue;
        }
        let t = Instant::now();
        let r = render_cad_preview_png(
            &sd,
            std::path::Path::new("/tmp/prof2.png"),
            960,
            600,
            1.0,
            0.0,
            0.0,
            None,
        );
        println!("  render scoped {:?} {:?}", t.elapsed(), r);
    }
}
