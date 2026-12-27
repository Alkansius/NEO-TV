//! Compact OneOS-style bottom system resource monitor strip for neotv-settings.
//!
//! Displays:
//!   1. Live multi-core CPU scrolling Bezier area chart (`/proc/stat`, zero-fork)
//!   2. Vertical RAM rounded tank with Used / Free stats (`/proc/meminfo`, zero-fork)
//!   3. Semicircular 200° arc gauges for System/NVMe and secondary HDD/Media drives (`df -kP`, cached 15s)

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::f64::consts::PI;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk4::cairo::{Antialias, Context, FontSlant, FontWeight, LineCap, LineJoin, LinearGradient};
use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, DrawingArea, Label, Orientation, Overlay, Stack};
use neotv_core::accent;
use neotv_core::i18n::{Lang, current_lang, pick};

const CPU_HISTORY_LEN: usize = 32;
const MAX_CPU_LINES: usize = 8;
const RAM_BAR_W: i32 = 26;
const RAM_BAR_H: i32 = 64;
const STORAGE_ARC_W: i32 = 78;
const STORAGE_ARC_H: i32 = 52;
const CPU_CHART_W: i32 = 240;
const CPU_CHART_H: i32 = 64;

#[derive(Clone, Copy, Default)]
struct CpuSample {
    total: u64,
    idle: u64,
}

#[derive(Clone)]
struct DiskSnapshot {
    label: String,
    frac: f64,
    free_gb: f64,
    total_gb: f64,
    mounted: bool,
}

struct SamplerState {
    cpu_prev_total: Option<CpuSample>,
    cpu_prev_cores: Vec<CpuSample>,
    last_storage_at: Option<Instant>,
    disks: Vec<DiskSnapshot>,
}

fn parse_cpu_line(line: &str) -> Option<CpuSample> {
    let mut parts = line.split_whitespace();
    let _label = parts.next()?;
    let vals: Vec<u64> = parts.filter_map(|s| s.parse::<u64>().ok()).collect();
    if vals.len() < 4 {
        return None;
    }
    let total: u64 = vals.iter().sum();
    let idle = vals[3].saturating_add(*vals.get(4).unwrap_or(&0));
    Some(CpuSample { total, idle })
}

fn read_cpu_samples() -> (Option<CpuSample>, Vec<CpuSample>) {
    let Ok(content) = fs::read_to_string("/proc/stat") else {
        return (None, Vec::new());
    };
    let mut total = None;
    let mut cores = Vec::new();
    for line in content.lines() {
        if line.starts_with("cpu ") {
            total = parse_cpu_line(line);
        } else if let Some(rest) = line.strip_prefix("cpu")
            && rest.chars().next().is_some_and(|c| c.is_ascii_digit())
            && let Some(sample) = parse_cpu_line(line)
        {
            cores.push(sample);
        } else if !cores.is_empty() && !line.starts_with("cpu") {
            break;
        }
    }
    if cores.is_empty()
        && let Some(tot) = total
    {
        cores.push(tot);
    }
    (total, cores)
}

fn sample_delta_frac(cur: CpuSample, prev: CpuSample) -> f64 {
    let dt = cur.total.saturating_sub(prev.total);
    let di = cur.idle.saturating_sub(prev.idle);
    if dt > 0 {
        (dt.saturating_sub(di) as f64 / dt as f64).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn bucket_core_fracs(core_fracs: &[f64], num_lines: usize) -> Vec<f64> {
    if core_fracs.is_empty() || num_lines == 0 {
        return vec![0.0; num_lines.max(1)];
    }
    let mut out = Vec::with_capacity(num_lines);
    let len = core_fracs.len();
    for b in 0..num_lines {
        let start = b * len / num_lines;
        let end = ((b + 1) * len / num_lines).max(start + 1).min(len);
        let sum: f64 = core_fracs[start..end].iter().sum();
        out.push((sum / (end - start) as f64).clamp(0.0, 1.0));
    }
    out
}

/// Returns `(used_fraction, free_gb, used_gb)`.
fn read_mem_usage() -> (f64, f64, f64) {
    let Ok(content) = fs::read_to_string("/proc/meminfo") else {
        return (0.0, 0.0, 0.0);
    };
    let mut total_kb = 0u64;
    let mut avail_kb = 0u64;
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            total_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
            avail_kb = rest
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    if total_kb == 0 {
        return (0.0, 0.0, 0.0);
    }
    let used_kb = total_kb.saturating_sub(avail_kb);
    let kib_to_gb = 1024.0 * 1024.0;
    (
        (used_kb as f64 / total_kb as f64).clamp(0.0, 1.0),
        avail_kb as f64 / kib_to_gb,
        used_kb as f64 / kib_to_gb,
    )
}

/// Runs POSIX `df -kP <path>` (compatible with both BusyBox and GNU coreutils).
/// Returns `(source, total_kb, used_kb, avail_kb)`.
fn read_df_k(path: &str) -> Option<(String, u64, u64, u64)> {
    let out = Command::new("df")
        .args(["-kP", path])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let data_line = text.lines().nth(1)?;
    let cols: Vec<&str> = data_line.split_whitespace().collect();
    if cols.len() < 5 {
        return None;
    }
    let total_kb = cols[1].parse::<u64>().ok()?;
    let used_kb = cols[2].parse::<u64>().ok()?;
    let avail_kb = cols[3].parse::<u64>().ok()?;
    if total_kb == 0 {
        return None;
    }
    Some((cols[0].to_string(), total_kb, used_kb, avail_kb))
}

fn base_block_dev(source: &str) -> Option<String> {
    let name = Path::new(source).file_name()?.to_str()?;
    if name.starts_with("nvme") || name.starts_with("mmcblk") {
        let base = name.split('p').next()?;
        return (!base.is_empty()).then(|| base.to_string());
    }
    let trimmed = name.trim_end_matches(|c: char| c.is_ascii_digit());
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn has_nvme_block() -> bool {
    fs::read_dir("/sys/block").is_ok_and(|rd| {
        rd.flatten()
            .any(|e| e.file_name().to_string_lossy().starts_with("nvme"))
    })
}

fn classify_root_label(source: &str) -> String {
    if source.contains("nvme") {
        return "NVMe".to_string();
    }
    if let Some(base) = base_block_dev(source)
        && let Ok(rot) = fs::read_to_string(format!("/sys/block/{base}/queue/rotational"))
    {
        return match rot.trim() {
            "0" => "SSD".to_string(),
            "1" => "HDD".to_string(),
            _ => "System".to_string(),
        };
    }
    if has_nvme_block() {
        "NVMe /".to_string()
    } else {
        "System".to_string()
    }
}

fn secondary_disk_label(source: &str, mount_point: &str) -> String {
    let kind = if source.contains("nvme") {
        "NVMe"
    } else if let Some(base) = base_block_dev(source)
        && let Ok(rot) = fs::read_to_string(format!("/sys/block/{base}/queue/rotational"))
        && rot.trim() == "0"
    {
        "SSD"
    } else {
        "HDD"
    };
    if let Some(base) = Path::new(mount_point).file_name().and_then(|n| n.to_str()) {
        let lower = base.to_ascii_lowercase();
        let is_generic_dev = lower.starts_with("sd")
            || lower.starts_with("nvme")
            || lower.starts_with("vd")
            || lower.starts_with("mmcblk");
        if !base.is_empty() && !is_generic_dev && base.len() <= 10 {
            return format!("{kind} · {base}");
        }
    }
    kind.to_string()
}

fn discover_storage_slots() -> Vec<DiskSnapshot> {
    let kib_to_gb = 1024.0 * 1024.0;
    let mut slots = Vec::new();
    let mut seen_sources = HashSet::new();

    // Slot 0: System / NVMe root partition
    let root_source = if let Some((src, total_kb, used_kb, avail_kb)) = read_df_k("/") {
        let label = classify_root_label(&src);
        seen_sources.insert(src.clone());
        slots.push(DiskSnapshot {
            label,
            frac: (used_kb as f64 / total_kb as f64).clamp(0.0, 1.0),
            free_gb: avail_kb as f64 / kib_to_gb,
            total_gb: total_kb as f64 / kib_to_gb,
            mounted: true,
        });
        src
    } else {
        slots.push(DiskSnapshot {
            label: if has_nvme_block() {
                "NVMe".to_string()
            } else {
                "System".to_string()
            },
            frac: 0.0,
            free_gb: 0.0,
            total_gb: 0.0,
            mounted: false,
        });
        String::new()
    };

    // Secondary HDD / NVMe data mounts under /media, /mnt, /run/media (cap at 2)
    let mut found_secondary = 0usize;
    if let Ok(mounts) = fs::read_to_string("/proc/mounts") {
        for line in mounts.lines() {
            if found_secondary >= 2 {
                break;
            }
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() < 3 {
                continue;
            }
            let source = cols[0];
            let mp = cols[1].replace("\\040", " ");
            let fstype = cols[2];
            if !mp.starts_with("/media/")
                && !mp.starts_with("/mnt/")
                && !mp.starts_with("/run/media/")
            {
                continue;
            }
            if !matches!(
                fstype,
                "ext4" | "ext3" | "ext2" | "ntfs" | "ntfs3" | "fuseblk" | "exfat" | "vfat"
                    | "btrfs" | "xfs" | "zfs"
            ) {
                continue;
            }
            if !source.starts_with("/dev/") || source == root_source || seen_sources.contains(source)
            {
                continue;
            }
            if let Some((df_src, total_kb, used_kb, avail_kb)) = read_df_k(&mp) {
                if df_src == root_source || seen_sources.contains(&df_src) {
                    continue;
                }
                seen_sources.insert(source.to_string());
                seen_sources.insert(df_src);
                slots.push(DiskSnapshot {
                    label: secondary_disk_label(source, &mp),
                    frac: (used_kb as f64 / total_kb as f64).clamp(0.0, 1.0),
                    free_gb: avail_kb as f64 / kib_to_gb,
                    total_gb: total_kb as f64 / kib_to_gb,
                    mounted: true,
                });
                found_secondary += 1;
            }
        }
    }

    // Fallback for preview containers / host bind-mounted media directories
    if found_secondary == 0 {
        let mut fallback_added = false;
        for cand in ["/mnt/hdd/Media", "/mnt/hdd/Media/Music"] {
            if Path::new(cand).is_dir()
                && let Some((_, total_kb, used_kb, avail_kb)) = read_df_k(cand)
            {
                slots.push(DiskSnapshot {
                    label: "HDD · Media".to_string(),
                    frac: (used_kb as f64 / total_kb as f64).clamp(0.0, 1.0),
                    free_gb: avail_kb as f64 / kib_to_gb,
                    total_gb: total_kb as f64 / kib_to_gb,
                    mounted: true,
                });
                fallback_added = true;
                break;
            }
        }
        if !fallback_added {
            slots.push(DiskSnapshot {
                label: "HDD".to_string(),
                frac: 0.0,
                free_gb: 0.0,
                total_gb: 0.0,
                mounted: false,
            });
        }
    }

    slots
}

fn format_capacity(gb: f64) -> String {
    if gb >= 1000.0 {
        format!("{:.1} TB", gb / 1024.0)
    } else if gb >= 100.0 {
        format!("{gb:.0} GB")
    } else {
        format!("{gb:.1} GB")
    }
}

fn format_cap_compact(gb: f64) -> String {
    if gb >= 1000.0 {
        format!("{:.1}T", gb / 1024.0)
    } else {
        format!("{gb:.0}G")
    }
}

fn draw_rounded_rect(cr: &Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let rad = r.min(w * 0.5).min(h * 0.5).max(0.0);
    cr.new_sub_path();
    cr.arc(x + w - rad, y + rad, rad, -PI * 0.5, 0.0);
    cr.arc(x + w - rad, y + h - rad, rad, 0.0, PI * 0.5);
    cr.arc(x + rad, y + h - rad, rad, PI * 0.5, PI);
    cr.arc(x + rad, y + rad, rad, PI, 1.5 * PI);
    cr.close_path();
}

fn draw_ram_tank(cr: &Context, w: f64, h: f64, frac: f64) {
    cr.set_antialias(Antialias::Best);
    let pal = accent::current_accent();
    let (ar, ag, ab) = pal.rgb;
    let (br, bg, bb) = pal.bright_rgb;

    let pad = 0.75;
    let cw = (w - pad * 2.0).max(1.0);
    let ch = (h - pad * 2.0).max(1.0);
    let radius = 4.0;

    cr.save().ok();
    draw_rounded_rect(cr, pad, pad, cw, ch, radius);
    cr.clip();

    cr.set_source_rgba(148.0 / 255.0, 163.0 / 255.0, 184.0 / 255.0, 0.16);
    let _ = cr.paint();

    let fill_frac = frac.clamp(0.0, 1.0);
    let fill_h = (ch * fill_frac).clamp(0.0, ch);
    if fill_h > 0.5 {
        let fy = pad + ch - fill_h;
        let grad = LinearGradient::new(0.0, pad + ch, 0.0, fy);
        grad.add_color_stop_rgba(0.0, ar, ag, ab, 0.88);
        grad.add_color_stop_rgba(1.0, br, bg, bb, 0.96);
        let _ = cr.set_source(&grad);
        cr.rectangle(pad, fy, cw, fill_h);
        let _ = cr.fill();

        cr.set_source_rgba(1.0, 1.0, 1.0, 0.42);
        cr.set_line_width(1.2);
        cr.move_to(pad, fy + 0.6);
        cr.line_to(pad + cw, fy + 0.6);
        let _ = cr.stroke();
    }
    cr.restore().ok();

    draw_rounded_rect(cr, pad, pad, cw, ch, radius);
    cr.set_source_rgba(1.0, 1.0, 1.0, 0.16);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

fn draw_storage_arc(cr: &Context, w: f64, h: f64, frac: f64, mounted: bool) {
    cr.set_antialias(Antialias::Best);
    cr.set_line_cap(LineCap::Round);

    let pal = accent::current_accent();
    let (ar, ag, ab) = pal.rgb;
    let (br, bg, bb) = pal.bright_rgb;

    let cx = w * 0.5;
    let cy = h * 0.68;
    let r = (w.min(h * 1.38) * 0.5 - 7.5).max(12.0);
    let stroke_w = 7.4;

    let start = 170.0_f64.to_radians();
    let sweep = 200.0_f64.to_radians();
    let end_full = start + sweep;

    cr.new_path();
    cr.arc(cx, cy, r, start, end_full);
    cr.set_line_width(stroke_w);
    cr.set_source_rgba(1.0, 1.0, 1.0, if mounted { 0.14 } else { 0.08 });
    let _ = cr.stroke();

    if !mounted {
        return;
    }

    let clamped = frac.clamp(0.0, 1.0);
    if clamped > 0.005 {
        let end_val = start + sweep * clamped;
        cr.new_path();
        cr.arc(cx, cy, r, start, end_val);
        cr.set_line_width(stroke_w + 4.0);
        cr.set_source_rgba(ar, ag, ab, 0.22);
        let _ = cr.stroke();

        cr.new_path();
        cr.arc(cx, cy, r, start, end_val);
        cr.set_line_width(stroke_w);
        let grad = LinearGradient::new(cx - r, cy, cx + r, cy);
        grad.add_color_stop_rgba(0.0, ar, ag, ab, 0.96);
        grad.add_color_stop_rgba(1.0, br, bg, bb, 1.0);
        let _ = cr.set_source(&grad);
        let _ = cr.stroke();
    }
}

fn trace_smooth_bezier(cr: &Context, coords: &[(f64, f64)]) {
    if coords.len() < 2 {
        return;
    }
    cr.move_to(coords[0].0, coords[0].1);
    for i in 0..(coords.len() - 1) {
        let (x0, y0) = coords[i];
        let (x1, y1) = coords[i + 1];
        let mid_x = (x0 + x1) * 0.5;
        cr.curve_to(mid_x, y0, mid_x, y1, x1, y1);
    }
}

fn draw_chart_grid(cr: &Context, left_pad: f64, top_pad: f64, pw: f64, ph: f64) {
    cr.select_font_face("Inter", FontSlant::Normal, FontWeight::Normal);
    cr.set_font_size(7.0);
    for pct in [100, 50] {
        let frac = pct as f64 / 100.0;
        let y = top_pad + ph * (1.0 - frac);

        cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
        cr.set_line_width(0.8);
        cr.move_to(left_pad, y);
        cr.line_to(left_pad + pw, y);
        let _ = cr.stroke();

        cr.set_source_rgba(203.0 / 255.0, 213.0 / 255.0, 225.0 / 255.0, 0.48);
        let txt = format!("{pct}");
        let tx = if pct >= 100 { 0.0 } else { 4.5 };
        cr.move_to(tx, y + 2.5);
        let _ = cr.show_text(&txt);
    }

    cr.set_source_rgba(1.0, 1.0, 1.0, 0.16);
    cr.set_line_width(0.8);
    cr.move_to(left_pad, top_pad);
    cr.line_to(left_pad, top_pad + ph);
    cr.line_to(left_pad + pw, top_pad + ph);
    let _ = cr.stroke();
}

fn draw_cpu_multicore_chart(cr: &Context, w: f64, h: f64, histories: &[VecDeque<f64>]) {
    cr.set_antialias(Antialias::Best);
    cr.set_line_join(LineJoin::Round);
    cr.set_line_cap(LineCap::Round);

    let left_pad = 19.0;
    let top_pad = 4.0;
    let right_pad = 2.0;
    let bot_pad = 4.0;
    let pw = (w - left_pad - right_pad).max(10.0);
    let ph = (h - top_pad - bot_pad).max(8.0);
    draw_chart_grid(cr, left_pad, top_pad, pw, ph);

    let Some(first) = histories.first() else {
        return;
    };
    let n = first.len();
    if n < 2 {
        return;
    }

    let step_x = pw / (n.saturating_sub(1).max(1) as f64);
    let base_y = top_pad + ph;
    let pal = accent::current_accent();
    let palette: [(f64, f64, f64); 8] = [
        pal.bright_rgb,
        (0.76, 0.94, 1.0),
        (0.32, 0.88, 0.74),
        (0.66, 0.76, 1.0),
        (0.45, 0.92, 0.95),
        (0.86, 0.92, 0.98),
        (0.26, 0.78, 0.88),
        (0.55, 0.84, 0.96),
    ];

    let env_coords: Vec<(f64, f64)> = (0..n)
        .map(|i| {
            let max_v = histories
                .iter()
                .filter_map(|hist| hist.get(i).copied())
                .fold(0.0f64, f64::max);
            (
                left_pad + i as f64 * step_x,
                top_pad + ph * (1.0 - max_v.clamp(0.0, 1.0)),
            )
        })
        .collect();
    cr.new_path();
    cr.move_to(left_pad, base_y);
    cr.line_to(env_coords[0].0, env_coords[0].1);
    for i in 0..(n - 1) {
        let (x0, y0) = env_coords[i];
        let (x1, y1) = env_coords[i + 1];
        let mid_x = (x0 + x1) * 0.5;
        cr.curve_to(mid_x, y0, mid_x, y1, x1, y1);
    }
    cr.line_to(env_coords[n - 1].0, base_y);
    cr.close_path();

    let fill = LinearGradient::new(0.0, top_pad, 0.0, base_y);
    fill.add_color_stop_rgba(0.0, pal.bright_rgb.0, pal.bright_rgb.1, pal.bright_rgb.2, 0.24);
    fill.add_color_stop_rgba(1.0, pal.rgb.0, pal.rgb.1, pal.rgb.2, 0.02);
    let _ = cr.set_source(&fill);
    let _ = cr.fill();

    let line_w = if histories.len() <= 4 { 1.4 } else { 1.1 };
    for (idx, hist) in histories.iter().enumerate() {
        if hist.len() < 2 {
            continue;
        }
        let coords: Vec<(f64, f64)> = hist
            .iter()
            .enumerate()
            .map(|(i, val)| {
                (
                    left_pad + i as f64 * step_x,
                    top_pad + ph * (1.0 - val.clamp(0.0, 1.0)),
                )
            })
            .collect();
        let (r, g, b) = palette[idx % palette.len()];
        cr.new_path();
        trace_smooth_bezier(cr, &coords);
        cr.set_source_rgba(r, g, b, if idx < 2 { 0.96 } else { 0.80 });
        cr.set_line_width(line_w);
        let _ = cr.stroke();
    }
}

#[derive(Clone)]
struct DiskSlotUi {
    area: DrawingArea,
    title_lbl: Label,
    pct_lbl: Label,
    sub_lbl: Label,
    cur_frac: Rc<Cell<f64>>,
    target_frac: Rc<Cell<f64>>,
    mounted: Rc<Cell<bool>>,
}

impl DiskSlotUi {
    fn new(snap: &DiskSnapshot, lang: Lang) -> Self {
        let cur_frac = Rc::new(Cell::new(snap.frac));
        let target_frac = Rc::new(Cell::new(snap.frac));
        let mounted = Rc::new(Cell::new(snap.mounted));

        let area = DrawingArea::builder()
            .content_width(STORAGE_ARC_W)
            .content_height(STORAGE_ARC_H)
            .halign(Align::Center)
            .valign(Align::Center)
            .can_focus(false)
            .can_target(false)
            .build();
        {
            let frac_c = Rc::clone(&cur_frac);
            let mnt_c = Rc::clone(&mounted);
            area.set_draw_func(move |_, cr, w, h| {
                draw_storage_arc(cr, w as f64, h as f64, frac_c.get(), mnt_c.get());
            });
        }

        let title_lbl = Label::new(None);
        title_lbl.add_css_class("eon-sysmon-title");
        title_lbl.set_halign(Align::Center);

        let pct_lbl = Label::new(None);
        pct_lbl.add_css_class("eon-sysmon-pct");
        pct_lbl.set_halign(Align::Center);
        pct_lbl.set_valign(Align::End);
        pct_lbl.set_margin_bottom(8);
        pct_lbl.set_can_target(false);

        let overlay = Overlay::new();
        overlay.set_size_request(STORAGE_ARC_W, STORAGE_ARC_H);
        overlay.set_halign(Align::Center);
        overlay.set_valign(Align::Center);
        overlay.set_child(Some(&area));
        overlay.add_overlay(&pct_lbl);

        let sub_lbl = Label::new(None);
        sub_lbl.add_css_class("eon-sysmon-sub");
        sub_lbl.set_halign(Align::Center);

        let col = gtk4::Box::new(Orientation::Vertical, 1);
        col.set_valign(Align::Center);
        col.set_halign(Align::Center);
        col.set_can_focus(false);
        col.append(&title_lbl);
        col.append(&overlay);
        col.append(&sub_lbl);

        let slot = Self {
            area,
            title_lbl,
            pct_lbl,
            sub_lbl,
            cur_frac,
            target_frac,
            mounted,
        };
        slot.apply(snap, lang);
        slot
    }

    fn apply(&self, snap: &DiskSnapshot, lang: Lang) {
        self.mounted.set(snap.mounted);
        self.target_frac.set(if snap.mounted { snap.frac } else { 0.0 });
        if snap.mounted && snap.total_gb > 0.0 {
            self.title_lbl
                .set_text(&format!("{} · {}", snap.label, format_cap_compact(snap.total_gb)));
            let pct = (snap.frac * 100.0).round() as u32;
            self.pct_lbl.set_text(&format!("{pct}%"));
            let free_word = pick(lang, "free", "вільно", "wolne", "frei", "libre");
            self.sub_lbl
                .set_text(&format!("{} {free_word}", format_capacity(snap.free_gb)));
        } else {
            self.title_lbl.set_text(&snap.label);
            self.pct_lbl.set_text("—");
            self.sub_lbl.set_text(pick(
                lang,
                "Not mounted",
                "Не підключено",
                "Niezamontowany",
                "Nicht eingehängt",
                "Non monté",
            ));
        }
    }

    fn parent_col(&self) -> Option<gtk4::Widget> {
        self.title_lbl.parent()
    }
}

#[derive(Clone)]
pub struct SystemMonitorStrip {
    root: gtk4::Box,
    cpu_area: DrawingArea,
    cpu_pct_lbl: Label,
    cpu_histories: Rc<RefCell<Vec<VecDeque<f64>>>>,
    cpu_display_last: Rc<RefCell<Vec<f64>>>,
    cpu_target_last: Rc<RefCell<Vec<f64>>>,
    cpu_num_lines: usize,
    ram_area: DrawingArea,
    ram_pct_lbl: Label,
    ram_used_lbl: Label,
    ram_free_lbl: Label,
    ram_cur: Rc<Cell<f64>>,
    ram_target: Rc<Cell<f64>>,
    disks_box: gtk4::Box,
    disk_slots: Rc<RefCell<Vec<DiskSlotUi>>>,
    sampler: Rc<RefCell<SamplerState>>,
    anim_source: Rc<RefCell<Option<glib::SourceId>>>,
    lang: Lang,
}

impl SystemMonitorStrip {
    pub fn new() -> Self {
        let lang = current_lang();

        let root = gtk4::Box::new(Orientation::Horizontal, 18);
        root.add_css_class("eon-sysmon-strip");
        root.set_halign(Align::Center);
        root.set_valign(Align::Center);
        root.set_size_request(838, 108);
        root.set_margin_top(18);
        root.set_can_focus(false);
        root.set_can_target(false);

        // --- 1. Multi-core CPU Scrolling Area Chart ---
        let (init_cpu_total, init_cpu_cores) = read_cpu_samples();
        let detected_cores = init_cpu_cores.len().max(1);
        let cpu_num_lines = detected_cores.clamp(1, MAX_CPU_LINES);

        let mut init_cpu_histories = Vec::with_capacity(cpu_num_lines);
        for _ in 0..cpu_num_lines {
            let mut d = VecDeque::with_capacity(CPU_HISTORY_LEN);
            for _ in 0..CPU_HISTORY_LEN {
                d.push_back(0.0);
            }
            init_cpu_histories.push(d);
        }
        let cpu_histories = Rc::new(RefCell::new(init_cpu_histories));
        let cpu_display_last = Rc::new(RefCell::new(vec![0.0f64; cpu_num_lines]));
        let cpu_target_last = Rc::new(RefCell::new(vec![0.0f64; cpu_num_lines]));

        let cpu_area = DrawingArea::builder()
            .content_width(CPU_CHART_W)
            .content_height(CPU_CHART_H)
            .hexpand(true)
            .halign(Align::Fill)
            .valign(Align::Center)
            .can_focus(false)
            .can_target(false)
            .build();
        {
            let hist_draw = Rc::clone(&cpu_histories);
            cpu_area.set_draw_func(move |_, cr, w, h| {
                draw_cpu_multicore_chart(cr, w as f64, h as f64, &hist_draw.borrow());
            });
        }

        let cpu_name = pick(lang, "CPU", "Процесор", "CPU", "CPU", "CPU");
        let cpu_title_text = if detected_cores > 1 {
            format!("{cpu_name} · {detected_cores}C")
        } else {
            cpu_name.to_string()
        };
        let cpu_title = Label::new(Some(&cpu_title_text));
        cpu_title.add_css_class("eon-sysmon-title");
        cpu_title.set_halign(Align::Start);
        cpu_title.set_hexpand(true);

        let cpu_pct_lbl = Label::new(Some("0%"));
        cpu_pct_lbl.add_css_class("eon-sysmon-pct-inline");
        cpu_pct_lbl.set_halign(Align::End);

        let cpu_hdr = gtk4::Box::new(Orientation::Horizontal, 8);
        cpu_hdr.append(&cpu_title);
        cpu_hdr.append(&cpu_pct_lbl);

        let cpu_col = gtk4::Box::new(Orientation::Vertical, 4);
        cpu_col.set_hexpand(true);
        cpu_col.set_valign(Align::Center);
        cpu_col.append(&cpu_hdr);
        cpu_col.append(&cpu_area);

        // --- 2. RAM Vertical Rounded Tank + Used / Free Stats ---
        let ram_cur = Rc::new(Cell::new(0.0f64));
        let ram_target = Rc::new(Cell::new(0.0f64));
        let ram_area = DrawingArea::builder()
            .content_width(RAM_BAR_W)
            .content_height(RAM_BAR_H)
            .halign(Align::Start)
            .valign(Align::Center)
            .can_focus(false)
            .can_target(false)
            .build();
        {
            let rc_draw = Rc::clone(&ram_cur);
            ram_area.set_draw_func(move |_, cr, w, h| {
                draw_ram_tank(cr, w as f64, h as f64, rc_draw.get());
            });
        }

        let ram_title = Label::new(Some("RAM"));
        ram_title.add_css_class("eon-sysmon-title");
        ram_title.set_halign(Align::Start);
        ram_title.set_hexpand(true);

        let ram_pct_lbl = Label::new(Some("0%"));
        ram_pct_lbl.add_css_class("eon-sysmon-pct-inline");
        ram_pct_lbl.set_halign(Align::End);

        let ram_hdr = gtk4::Box::new(Orientation::Horizontal, 8);
        ram_hdr.append(&ram_title);
        ram_hdr.append(&ram_pct_lbl);

        let used_lbl_word = pick(lang, "Used", "Зайнято", "Użyte", "Belegt", "Utilisé");
        let free_lbl_word = pick(lang, "Free", "Вільно", "Wolne", "Frei", "Libre");

        let ram_used_lbl = Label::new(Some(&format!("{used_lbl_word}: —")));
        ram_used_lbl.add_css_class("eon-sysmon-kv");
        ram_used_lbl.set_halign(Align::Start);

        let ram_free_lbl = Label::new(Some(&format!("{free_lbl_word}: —")));
        ram_free_lbl.add_css_class("eon-sysmon-kv");
        ram_free_lbl.set_halign(Align::Start);

        let make_legend = |cls: &str, text: &str| {
            let dot = gtk4::Box::new(Orientation::Vertical, 0);
            dot.add_css_class("eon-sysmon-legend-dot");
            dot.add_css_class(cls);
            dot.set_valign(Align::Center);
            let lbl = Label::new(Some(text));
            lbl.add_css_class("eon-sysmon-legend-text");
            let b = gtk4::Box::new(Orientation::Horizontal, 4);
            b.set_valign(Align::Center);
            b.append(&dot);
            b.append(&lbl);
            b
        };

        let ram_legend = gtk4::Box::new(Orientation::Horizontal, 10);
        ram_legend.set_margin_top(2);
        ram_legend.append(&make_legend("is-used", used_lbl_word));
        ram_legend.append(&make_legend("is-free", free_lbl_word));

        let ram_stats = gtk4::Box::new(Orientation::Vertical, 3);
        ram_stats.set_valign(Align::Center);
        ram_stats.append(&ram_hdr);
        ram_stats.append(&ram_used_lbl);
        ram_stats.append(&ram_free_lbl);
        ram_stats.append(&ram_legend);

        let ram_col = gtk4::Box::new(Orientation::Horizontal, 10);
        ram_col.set_valign(Align::Center);
        ram_col.append(&ram_area);
        ram_col.append(&ram_stats);

        // --- 3. NVMe + HDD Storage Semicircular Arc Gauges ---
        let initial_disks = discover_storage_slots();
        let disks_box = gtk4::Box::new(Orientation::Horizontal, 14);
        disks_box.set_valign(Align::Center);
        let mut initial_slots = Vec::with_capacity(initial_disks.len());
        for snap in &initial_disks {
            let slot = DiskSlotUi::new(snap, lang);
            if let Some(col) = slot.parent_col() {
                disks_box.append(&col);
            }
            initial_slots.push(slot);
        }
        let disk_slots = Rc::new(RefCell::new(initial_slots));

        let make_sep = || {
            let sep = gtk4::Box::new(Orientation::Vertical, 0);
            sep.add_css_class("eon-sysmon-sep");
            sep.set_vexpand(true);
            sep.set_margin_top(8);
            sep.set_margin_bottom(8);
            sep
        };

        root.append(&cpu_col);
        root.append(&make_sep());
        root.append(&ram_col);
        root.append(&make_sep());
        root.append(&disks_box);

        let sampler = Rc::new(RefCell::new(SamplerState {
            cpu_prev_total: init_cpu_total,
            cpu_prev_cores: init_cpu_cores,
            last_storage_at: Some(Instant::now()),
            disks: initial_disks,
        }));

        let this = Self {
            root,
            cpu_area,
            cpu_pct_lbl,
            cpu_histories,
            cpu_display_last,
            cpu_target_last,
            cpu_num_lines,
            ram_area,
            ram_pct_lbl,
            ram_used_lbl,
            ram_free_lbl,
            ram_cur,
            ram_target,
            disks_box,
            disk_slots,
            sampler,
            anim_source: Rc::new(RefCell::new(None)),
            lang,
        };
        this.refresh();

        let redraw_me = this.clone();
        accent::watch_accent(move |_| {
            redraw_me.queue_redraw();
        });

        this
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    pub fn start_polling(&self, stack: &Stack) {
        let me = self.clone();
        let stack_c = stack.clone();
        glib::timeout_add_local(Duration::from_millis(1500), move || {
            if me.root.is_mapped() && stack_c.visible_child_name().as_deref() == Some("home") {
                me.refresh();
            }
            glib::ControlFlow::Continue
        });
    }

    fn queue_redraw(&self) {
        self.cpu_area.queue_draw();
        self.ram_area.queue_draw();
        for slot in self.disk_slots.borrow().iter() {
            slot.area.queue_draw();
        }
    }

    fn ensure_anim_timer(&self) {
        if self.anim_source.borrow().is_some() {
            return;
        }
        let me = self.clone();
        let src_ref = Rc::clone(&self.anim_source);
        let id = glib::timeout_add_local(Duration::from_millis(33), move || {
            let mut moving = false;

            let rc = me.ram_cur.get();
            let rt = me.ram_target.get();
            if (rt - rc).abs() > 0.004 {
                me.ram_cur.set(rc + (rt - rc) * 0.16);
                me.ram_area.queue_draw();
                moving = true;
            } else {
                me.ram_cur.set(rt);
            }

            {
                let slots = me.disk_slots.borrow();
                for slot in slots.iter() {
                    let sc = slot.cur_frac.get();
                    let st = slot.target_frac.get();
                    if (st - sc).abs() > 0.004 {
                        slot.cur_frac.set(sc + (st - sc) * 0.16);
                        slot.area.queue_draw();
                        moving = true;
                    } else {
                        slot.cur_frac.set(st);
                    }
                }
            }

            let mut cpu_moved = false;
            {
                let mut disp = me.cpu_display_last.borrow_mut();
                let tgt = me.cpu_target_last.borrow();
                let mut hists = me.cpu_histories.borrow_mut();
                for i in 0..disp.len().min(tgt.len()).min(hists.len()) {
                    let cc = disp[i];
                    let ct = tgt[i];
                    let next = if (ct - cc).abs() > 0.004 {
                        cpu_moved = true;
                        cc + (ct - cc) * 0.16
                    } else {
                        ct
                    };
                    disp[i] = next;
                    if let Some(back) = hists[i].back_mut() {
                        *back = next;
                    }
                }
            }
            if cpu_moved {
                me.cpu_area.queue_draw();
                moving = true;
            }

            if moving {
                glib::ControlFlow::Continue
            } else {
                src_ref.borrow_mut().take();
                me.queue_redraw();
                glib::ControlFlow::Break
            }
        });
        *self.anim_source.borrow_mut() = Some(id);
    }

    fn refresh(&self) {
        let mut st = self.sampler.borrow_mut();

        // CPU
        let (cur_total, cur_cores) = read_cpu_samples();
        let cpu_total_frac = if let (Some(cur), Some(prev)) = (cur_total, st.cpu_prev_total) {
            sample_delta_frac(cur, prev)
        } else {
            0.0
        };
        st.cpu_prev_total = cur_total;
        let cpu_pct = (cpu_total_frac * 100.0).round() as u32;
        self.cpu_pct_lbl.set_text(&format!("{cpu_pct}%"));

        let mut core_fracs = Vec::with_capacity(cur_cores.len());
        for (i, &cur) in cur_cores.iter().enumerate() {
            let frac = st
                .cpu_prev_cores
                .get(i)
                .map(|&prev| sample_delta_frac(cur, prev))
                .unwrap_or(0.0);
            core_fracs.push(frac);
        }
        st.cpu_prev_cores = cur_cores;
        let bucketed = bucket_core_fracs(&core_fracs, self.cpu_num_lines);
        {
            let mut hists = self.cpu_histories.borrow_mut();
            let mut disp = self.cpu_display_last.borrow_mut();
            let mut tgt = self.cpu_target_last.borrow_mut();
            for i in 0..self.cpu_num_lines {
                let pv = tgt[i];
                let raw = bucketed[i];
                let smoothed = pv * 0.30 + raw * 0.70;
                if let Some(back) = hists[i].back_mut() {
                    *back = pv;
                }
                if hists[i].len() >= CPU_HISTORY_LEN {
                    hists[i].pop_front();
                }
                hists[i].push_back(pv);
                disp[i] = pv;
                tgt[i] = smoothed;
            }
        }

        // RAM
        let (ram_frac, free_gb, used_gb) = read_mem_usage();
        self.ram_target.set(ram_frac);
        let ram_pct = (ram_frac * 100.0).round() as u32;
        self.ram_pct_lbl.set_text(&format!("{ram_pct}%"));
        let used_word = pick(self.lang, "Used", "Зайнято", "Użyte", "Belegt", "Utilisé");
        let free_word = pick(self.lang, "Free", "Вільно", "Wolne", "Frei", "Libre");
        self.ram_used_lbl
            .set_text(&format!("{used_word}: {}", format_capacity(used_gb)));
        self.ram_free_lbl
            .set_text(&format!("{free_word}: {}", format_capacity(free_gb)));

        // Storage (NVMe + HDD, cached 15s)
        let need_storage = st
            .last_storage_at
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(15));
        if need_storage {
            st.disks = discover_storage_slots();
            st.last_storage_at = Some(Instant::now());
        }
        let disk_count = st.disks.len();
        let cur_len = self.disk_slots.borrow().len();
        if cur_len != disk_count {
            while let Some(c) = self.disks_box.first_child() {
                self.disks_box.remove(&c);
            }
            let mut next_slots = Vec::with_capacity(disk_count);
            for snap in &st.disks {
                let slot = DiskSlotUi::new(snap, self.lang);
                if let Some(col) = slot.parent_col() {
                    self.disks_box.append(&col);
                }
                next_slots.push(slot);
            }
            *self.disk_slots.borrow_mut() = next_slots;
        } else {
            let slots = self.disk_slots.borrow();
            for (slot, snap) in slots.iter().zip(st.disks.iter()) {
                slot.apply(snap, self.lang);
            }
        }
        drop(st);

        self.queue_redraw();
        self.ensure_anim_timer();
    }
}
