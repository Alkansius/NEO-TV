//! Minimalist floating right-side Monthly Calendar & bottom-right Weather widgets for NeoTV Shell.
//!
//! Weather uses keyless Open-Meteo + IP geolocation (`ipwho.is`), or manual override in
//! `~/.config/neotv/weather.conf` (`city=...`, `lat=...`, `lon=...`).

use std::cell::Cell;
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use gtk4::glib;
use gtk4::prelude::*;
use gtk4::{Align, Box as GtkBox, Grid, Image, Label, Orientation};
use neotv_core::i18n::Lang;
use serde_json::Value;

const USER_AGENT: &str = "NeoTV-Shell/0.1 (https://github.com/alkansius/NeoTV)";
const WEATHER_REFRESH_SECS: u64 = 1200; // 20 minutes

const MONTHS_UK: &[&str] = &[
    "Січень", "Лютий", "Березень", "Квітень", "Травень", "Червень",
    "Липень", "Серпень", "Вересень", "Жовтень", "Листопад", "Грудень",
];
const MONTHS_EN: &[&str] = &[
    "January", "February", "March", "April", "May", "June",
    "July", "August", "September", "October", "November", "December",
];
const MONTHS_PL: &[&str] = &[
    "Styczeń", "Luty", "Marzec", "Kwiecień", "Maj", "Czerwiec",
    "Lipiec", "Sierpień", "Wrzesień", "Październik", "Listopad", "Grudzień",
];
const MONTHS_DE: &[&str] = &[
    "Januar", "Februar", "März", "April", "Mai", "Juni",
    "Juli", "August", "September", "Oktober", "November", "Dezember",
];
const MONTHS_FR: &[&str] = &[
    "Janvier", "Février", "Mars", "Avril", "Mai", "Juin",
    "Juillet", "Août", "Septembre", "Octobre", "Novembre", "Décembre",
];
const DOW_UK: &[&str] = &["Пн", "Вт", "Ср", "Чт", "Пт", "Сб", "Нд"];
const DOW_EN: &[&str] = &["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];
const DOW_PL: &[&str] = &["Pn", "Wt", "Śr", "Cz", "Pt", "So", "Nd"];
const DOW_DE: &[&str] = &["Mo", "Di", "Mi", "Do", "Fr", "Sa", "So"];
const DOW_FR: &[&str] = &["Lu", "Ma", "Me", "Je", "Ve", "Sa", "Di"];

#[derive(Clone, Debug)]
pub struct WeatherData {
    pub temp_c: i32,
    pub city: String,
    pub icon_name: &'static str,
}

#[derive(Clone)]
pub struct CalendarWidget {
    root: GtkBox,
    header: Label,
    grid: Grid,
    last_ymd: Rc<Cell<(i32, i32, i32)>>,
    lang: Lang,
}

impl CalendarWidget {
    pub fn new(lang: Lang) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 6);
        root.add_css_class("neotv-calendar-block");
        root.set_halign(Align::End);
        root.set_valign(Align::Center);
        root.set_margin_end(34);
        root.set_can_target(false);

        let header = Label::new(None);
        header.add_css_class("neotv-cal-header");
        header.set_halign(Align::End);

        let grid = Grid::new();
        grid.add_css_class("neotv-cal-grid");
        grid.set_column_homogeneous(true);
        grid.set_row_homogeneous(true);
        grid.set_column_spacing(0);
        grid.set_row_spacing(0);
        grid.set_halign(Align::End);

        root.append(&header);
        root.append(&grid);

        let w = Self {
            root,
            header,
            grid,
            last_ymd: Rc::new(Cell::new((0, 0, 0))),
            lang,
        };
        w.refresh_if_needed();
        w
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    pub fn refresh_if_needed(&self) {
        let Ok(now) = glib::DateTime::now_local() else {
            return;
        };
        let year = now.year();
        let month = now.month(); // 1..=12
        let day = now.day_of_month(); // 1..=31
        if self.last_ymd.get() == (year, month, day) {
            return;
        }
        self.last_ymd.set((year, month, day));

        let m_idx = (month - 1).clamp(0, 11) as usize;
        let months = match self.lang {
            Lang::Uk => MONTHS_UK,
            Lang::Pl => MONTHS_PL,
            Lang::De => MONTHS_DE,
            Lang::Fr => MONTHS_FR,
            Lang::En => MONTHS_EN,
        };
        self.header.set_text(&format!("{} {year}", months[m_idx]));

        while let Some(child) = self.grid.first_child() {
            self.grid.remove(&child);
        }

        let dows = match self.lang {
            Lang::Uk => DOW_UK,
            Lang::Pl => DOW_PL,
            Lang::De => DOW_DE,
            Lang::Fr => DOW_FR,
            Lang::En => DOW_EN,
        };
        for (col, &name) in dows.iter().enumerate() {
            let lbl = Label::new(Some(name));
            lbl.add_css_class("neotv-cal-dow");
            lbl.set_halign(Align::Center);
            lbl.set_valign(Align::Center);

            let cell_box = GtkBox::new(Orientation::Vertical, 0);
            cell_box.add_css_class("neotv-cal-cell");
            cell_box.add_css_class("has-bottom-sep");
            if col < 6 {
                cell_box.add_css_class("has-right-sep");
            }
            cell_box.append(&lbl);
            self.grid.attach(&cell_box, col as i32, 0, 1, 1);
        }

        let first_dow = glib::DateTime::from_local(year, month, 1, 12, 0, 0.0)
            .map(|dt| dt.day_of_week() - 1) // 0=Mon..6=Sun
            .unwrap_or(0)
            .clamp(0, 6);

        let days_in_month = days_in_month(year, month);
        let prev_month_days = if month == 1 {
            days_in_month_raw(year - 1, 12)
        } else {
            days_in_month_raw(year, month - 1)
        };

        for cell in 0..42 {
            let row = (cell / 7) + 1;
            let col = cell % 7;
            let day_num = cell - first_dow + 1;

            let lbl = if day_num < 1 {
                let l = Label::new(Some(&(prev_month_days + day_num).to_string()));
                l.add_css_class("neotv-cal-day");
                l.add_css_class("is-muted");
                l
            } else if day_num > days_in_month {
                let l = Label::new(Some(&(day_num - days_in_month).to_string()));
                l.add_css_class("neotv-cal-day");
                l.add_css_class("is-muted");
                l
            } else {
                let l = Label::new(Some(&day_num.to_string()));
                l.add_css_class("neotv-cal-day");
                if day_num == day {
                    l.add_css_class("is-today");
                }
                l
            };
            lbl.set_halign(Align::Center);
            lbl.set_valign(Align::Center);
            lbl.set_width_chars(2);

            let cell_box = GtkBox::new(Orientation::Vertical, 0);
            cell_box.add_css_class("neotv-cal-cell");
            if col < 6 {
                cell_box.add_css_class("has-right-sep");
            }
            if row < 6 {
                cell_box.add_css_class("has-bottom-sep");
            }
            cell_box.set_halign(Align::Fill);
            cell_box.set_valign(Align::Fill);
            cell_box.append(&lbl);
            self.grid.attach(&cell_box, col, row, 1, 1);

            if row == 6 && col == 6 {
                break;
            }
        }
    }
}

fn is_leap(y: i32) -> bool {
    (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0)
}

fn days_in_month_raw(year: i32, month: i32) -> i32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

fn days_in_month(year: i32, month: i32) -> i32 {
    days_in_month_raw(year, month)
}

#[derive(Clone)]
pub struct WeatherWidget {
    root: GtkBox,
    icon: Image,
    temp: Label,
    unit: Label,
    city: Label,
}

impl WeatherWidget {
    pub fn new() -> Self {
        let icon = Image::from_icon_name("weather-few-clouds-symbolic");
        icon.set_pixel_size(58);
        icon.add_css_class("neotv-weather-icon");
        icon.set_valign(Align::Center);

        let temp = Label::new(Some("--"));
        temp.add_css_class("neotv-weather-temp");
        temp.set_valign(Align::Baseline);

        let unit = Label::new(Some("C"));
        unit.add_css_class("neotv-weather-unit");
        unit.set_valign(Align::Baseline);

        let city = Label::new(Some(""));
        city.add_css_class("neotv-weather-city");
        city.set_valign(Align::Baseline);

        let root = GtkBox::new(Orientation::Horizontal, 14);
        root.add_css_class("neotv-weather-block");
        root.set_halign(Align::End);
        root.set_valign(Align::End);
        root.set_margin_bottom(26);
        root.set_margin_end(34);
        root.set_can_target(false);
        root.append(&icon);
        root.append(&temp);
        root.append(&unit);
        root.append(&city);

        Self {
            root,
            icon,
            temp,
            unit,
            city,
        }
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    pub fn apply(&self, data: &WeatherData) {
        self.icon.set_icon_name(Some(data.icon_name));
        self.temp.set_text(&format!("{}", data.temp_c));
        self.unit.set_text("°C");
        self.city.set_text(&data.city);
    }
}

fn weather_conf_path() -> PathBuf {
    let base = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(home).join(".config")
        });
    base.join("neotv").join("weather.conf")
}

fn read_weather_override() -> Option<(f64, f64, String)> {
    let text = fs::read_to_string(weather_conf_path()).ok()?;
    let mut lat = None;
    let mut lon = None;
    let mut city = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "lat" => lat = v.trim().parse::<f64>().ok(),
                "lon" => lon = v.trim().parse::<f64>().ok(),
                "city" => city = v.trim().to_string(),
                _ => {}
            }
        }
    }
    Some((lat?, lon?, city))
}

fn curl_json(url: &str) -> Option<Value> {
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", "8", "-A", USER_AGENT, url])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

fn wmo_icon_name(code: i64, is_day: bool) -> &'static str {
    match code {
        0 => {
            if is_day {
                "weather-clear-symbolic"
            } else {
                "weather-clear-night-symbolic"
            }
        }
        1..=2 => {
            if is_day {
                "weather-few-clouds-symbolic"
            } else {
                "weather-few-clouds-night-symbolic"
            }
        }
        3 => "weather-overcast-symbolic",
        45 | 48 => "weather-fog-symbolic",
        51..=67 | 80..=82 => "weather-showers-symbolic",
        71..=77 | 85..=86 => "weather-snow-symbolic",
        95..=99 => "weather-storm-symbolic",
        _ => "weather-few-clouds-symbolic",
    }
}

fn fetch_weather() -> Option<WeatherData> {
    let (lat, lon, city) = if let Some(ov) = read_weather_override() {
        ov
    } else if let Some(geo) = curl_json("https://ipwho.is/")
        && geo.get("success").and_then(Value::as_bool).unwrap_or(true)
        && let (Some(la), Some(lo)) = (
            geo.get("latitude").and_then(Value::as_f64),
            geo.get("longitude").and_then(Value::as_f64),
        )
    {
        let c = geo
            .get("city")
            .and_then(Value::as_str)
            .unwrap_or("Kyiv")
            .to_string();
        (la, lo, c)
    } else {
        (50.4501, 30.5234, "Kyiv".to_string())
    };

    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,weather_code,is_day&timezone=auto"
    );
    let data = curl_json(&url)?;
    let cur = data.get("current")?;
    let temp = cur.get("temperature_2m")?.as_f64()?.round() as i32;
    let code = cur.get("weather_code").and_then(Value::as_i64).unwrap_or(1);
    let is_day = cur.get("is_day").and_then(Value::as_i64).unwrap_or(1) != 0;

    Some(WeatherData {
        temp_c: temp,
        city,
        icon_name: wmo_icon_name(code, is_day),
    })
}

pub fn spawn_weather_poller() -> Receiver<WeatherData> {
    let (tx, rx) = mpsc::channel::<WeatherData>();
    thread::Builder::new()
        .name("neotv-weather".into())
        .spawn(move || loop {
            if let Some(data) = fetch_weather()
                && tx.send(data).is_err()
            {
                break;
            }
            thread::sleep(Duration::from_secs(WEATHER_REFRESH_SECS));
        })
        .ok();
    rx
}
