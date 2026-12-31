//! Minimalist floating right-side Monthly Calendar & bottom-right Weather widgets for NeoTV Shell.
//!
//! Weather uses keyless Open-Meteo + multi-provider IP geolocation (`ip-api.com`, `ipapi.co`,
//! `geojs.io`, `ipwho.is`), timezone fallback, or manual override in
//! `~/.config/neotv/weather.conf` (`city=...`, optional `lat=...`, `lon=...`).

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
use gtk4::{
    Align, Box as GtkBox, Grid, Image, Label, Orientation, Overlay, Revealer,
    RevealerTransitionType, pango,
};
use neotv_core::i18n::{Lang, pick};
use serde_json::Value;

const USER_AGENT: &str = "NeoTV-Shell/0.1 (https://github.com/alkansius/NeoTV)";
const WEATHER_REFRESH_SECS: u64 = 1200; // 20 minutes
const WEATHER_RETRY_SECS: u64 = 15;
const WEATHER_POLL_SECS: u64 = 3;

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
    holidays_revealer: Revealer,
    holidays_title: Label,
    holidays_box: Grid,
    holidays_allowed: Rc<Cell<bool>>,
    has_holidays: Rc<Cell<bool>>,
    last_ymd: Rc<Cell<(i32, i32, i32)>>,
    lang: Lang,
}

#[derive(Clone, Copy)]
struct HolidayEntry {
    day: i32,
    ua: bool,
    fi: bool,
    name: &'static str,
}

impl CalendarWidget {
    pub fn new(lang: Lang) -> Self {
        let root = GtkBox::new(Orientation::Vertical, 4);
        root.add_css_class("neotv-calendar-block");
        root.set_halign(Align::End);
        root.set_valign(Align::Center);
        root.set_vexpand(true);
        root.set_margin_top(6);
        root.set_margin_bottom(6);
        root.set_can_target(false);

        let header = Label::new(None);
        header.add_css_class("neotv-cal-header");
        header.set_halign(Align::End);

        let grid = Grid::new();
        grid.add_css_class("neotv-cal-grid");
        grid.set_column_homogeneous(true);
        grid.set_row_homogeneous(false);
        grid.set_column_spacing(0);
        grid.set_row_spacing(0);
        grid.set_halign(Align::End);

        root.append(&header);
        root.append(&grid);

        let holidays_title = Label::new(None);
        holidays_title.add_css_class("neotv-cal-hol-title");
        holidays_title.set_halign(Align::Start);

        let holidays_box = Grid::new();
        holidays_box.add_css_class("neotv-cal-holidays");
        holidays_box.set_column_spacing(14);
        holidays_box.set_row_spacing(3);
        holidays_box.set_halign(Align::Start);

        let holidays_panel = GtkBox::new(Orientation::Vertical, 4);
        holidays_panel.add_css_class("neotv-cal-holidays-panel");
        holidays_panel.set_halign(Align::Start);
        holidays_panel.set_valign(Align::Start);
        holidays_panel.append(&holidays_title);
        holidays_panel.append(&holidays_box);

        let holidays_revealer = Revealer::builder()
            .transition_type(RevealerTransitionType::Crossfade)
            .transition_duration(200)
            .halign(Align::Start)
            .valign(Align::Start)
            .margin_top(20)
            .margin_start(34)
            .margin_end(420)
            .can_target(false)
            .reveal_child(false)
            .child(&holidays_panel)
            .build();

        let w = Self {
            root,
            header,
            grid,
            holidays_revealer,
            holidays_title,
            holidays_box,
            holidays_allowed: Rc::new(Cell::new(true)),
            has_holidays: Rc::new(Cell::new(false)),
            last_ymd: Rc::new(Cell::new((0, 0, 0))),
            lang,
        };
        w.refresh_if_needed();
        w
    }

    pub fn widget(&self) -> &GtkBox {
        &self.root
    }

    pub fn holidays_widget(&self) -> &Revealer {
        &self.holidays_revealer
    }

    pub fn set_holidays_visible(&self, visible: bool) {
        self.holidays_allowed.set(visible);
        self.holidays_revealer
            .set_reveal_child(visible && self.has_holidays.get());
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
        while let Some(child) = self.holidays_box.first_child() {
            self.holidays_box.remove(&child);
        }

        let month_holidays = holidays_for_month(year, month, self.lang);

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

        let total_weeks = ((first_dow + days_in_month + 6) / 7).clamp(5, 6);
        for cell in 0..(total_weeks * 7) {
            let row = (cell / 7) + 1;
            let col = cell % 7;
            let day_num = cell - first_dow + 1;

            let mut hol_ua = false;
            let mut hol_fi = false;
            let mut hol_tip: Option<String> = None;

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
                let day_hits: Vec<&HolidayEntry> =
                    month_holidays.iter().filter(|h| h.day == day_num).collect();
                for h in &day_hits {
                    hol_ua |= h.ua;
                    hol_fi |= h.fi;
                }
                if !day_hits.is_empty() {
                    let tip = day_hits
                        .iter()
                        .map(|h| {
                            let tag = match (h.ua, h.fi) {
                                (true, true) => "UA/FI",
                                (true, false) => "UA",
                                (false, true) => "FI",
                                (false, false) => "",
                            };
                            format!("{tag}: {}", h.name)
                        })
                        .collect::<Vec<_>>()
                        .join(" · ");
                    hol_tip = Some(tip);
                }
                if day_num == day {
                    l.add_css_class("is-today");
                } else if hol_ua && hol_fi {
                    l.add_css_class("is-holiday-both");
                } else if hol_ua {
                    l.add_css_class("is-holiday-ua");
                } else if hol_fi {
                    l.add_css_class("is-holiday-fi");
                }
                l
            };
            lbl.set_halign(Align::Center);
            lbl.set_valign(Align::Center);
            lbl.set_width_chars(2);

            let cell_overlay = Overlay::new();
            cell_overlay.set_halign(Align::Center);
            cell_overlay.set_valign(Align::Center);
            cell_overlay.set_child(Some(&lbl));

            if hol_ua || hol_fi {
                let dots = GtkBox::new(Orientation::Horizontal, 3);
                dots.set_halign(Align::Center);
                dots.set_valign(Align::End);
                if hol_ua {
                    let d = GtkBox::new(Orientation::Horizontal, 0);
                    d.add_css_class("neotv-cal-dot");
                    d.add_css_class("is-ua");
                    dots.append(&d);
                }
                if hol_fi {
                    let d = GtkBox::new(Orientation::Horizontal, 0);
                    d.add_css_class("neotv-cal-dot");
                    d.add_css_class("is-fi");
                    dots.append(&d);
                }
                cell_overlay.add_overlay(&dots);
            }

            let cell_box = GtkBox::new(Orientation::Vertical, 0);
            cell_box.add_css_class("neotv-cal-cell");
            if col < 6 {
                cell_box.add_css_class("has-right-sep");
            }
            if row < total_weeks {
                cell_box.add_css_class("has-bottom-sep");
            }
            if let Some(tip) = hol_tip {
                cell_box.set_tooltip_text(Some(&tip));
            }
            cell_box.set_halign(Align::Fill);
            cell_box.set_valign(Align::Fill);
            cell_box.append(&cell_overlay);

            self.grid.attach(&cell_box, col, row, 1, 1);
        }

        // Left-side top holiday events list (auto-hidden when XMB menu expands).
        let hol_prefix = pick(
            self.lang,
            "Holidays",
            "Свята",
            "Święta",
            "Feiertage",
            "Jours fériés",
        );
        self.holidays_title
            .set_text(&format!("{hol_prefix} · {}", months[m_idx]));

        for (i, entry) in month_holidays.iter().take(6).enumerate() {
            let row = GtkBox::new(Orientation::Horizontal, 6);
            row.add_css_class("neotv-cal-hol-row");
            row.set_halign(Align::Start);

            let day_lbl = Label::new(Some(&format!("{:02}", entry.day)));
            day_lbl.add_css_class("neotv-cal-hol-day");
            if entry.day == day {
                day_lbl.add_css_class("is-today");
            }
            row.append(&day_lbl);

            if entry.ua {
                let b = Label::new(Some("UA"));
                b.add_css_class("neotv-cal-hol-badge");
                b.add_css_class("is-ua");
                row.append(&b);
            }
            if entry.fi {
                let b = Label::new(Some("FI"));
                b.add_css_class("neotv-cal-hol-badge");
                b.add_css_class("is-fi");
                row.append(&b);
            }

            let name_lbl = Label::new(Some(entry.name));
            name_lbl.add_css_class("neotv-cal-hol-name");
            name_lbl.set_ellipsize(pango::EllipsizeMode::End);
            name_lbl.set_max_width_chars(24);
            name_lbl.set_halign(Align::Start);
            row.append(&name_lbl);

            let col = (i % 3) as i32;
            let row_idx = (i / 3) as i32;
            self.holidays_box.attach(&row, col, row_idx, 1, 1);
        }
        let has_hols = !month_holidays.is_empty();
        self.has_holidays.set(has_hols);
        self.holidays_revealer
            .set_reveal_child(self.holidays_allowed.get() && has_hols);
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

fn add_days(mut y: i32, mut m: i32, mut d: i32, delta: i32) -> (i32, i32, i32) {
    d += delta;
    while d > days_in_month_raw(y, m) {
        d -= days_in_month_raw(y, m);
        m += 1;
        if m > 12 {
            m = 1;
            y += 1;
        }
    }
    while d < 1 {
        m -= 1;
        if m < 1 {
            m = 12;
            y -= 1;
        }
        d += days_in_month_raw(y, m);
    }
    (y, m, d)
}

fn weekday_sun0(y: i32, m: i32, d: i32) -> i32 {
    const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
    let y = if m < 3 { y - 1 } else { y };
    (y + y / 4 - y / 100 + y / 400 + T[(m - 1) as usize] + d).rem_euclid(7)
}

/// Western Gregorian Easter Sunday (Meeus/Jones/Butcher).
fn gregorian_easter(y: i32) -> (i32, i32, i32) {
    let a = y % 19;
    let b = y / 100;
    let c = y % 100;
    let d = b / 4;
    let e = b % 4;
    let f = (b + 8) / 25;
    let g = (b - f + 1) / 3;
    let h = (19 * a + b - d - g + 15) % 30;
    let i = c / 4;
    let k = c % 4;
    let l = (32 + 2 * e + 2 * i - h - k) % 7;
    let m = (a + 11 * h + 22 * l) / 451;
    let month = (h + l - 7 * m + 114) / 31;
    let day = ((h + l - 7 * m + 114) % 31) + 1;
    (y, month, day)
}

/// Orthodox Easter Sunday (Meeus Julian algorithm shifted to Gregorian calendar).
fn orthodox_easter(y: i32) -> (i32, i32, i32) {
    let a = y % 4;
    let b = y % 7;
    let c = y % 19;
    let d = (19 * c + 15) % 30;
    let e = (2 * a + 4 * b - d + 34) % 7;
    let jul_month = (d + e + 114) / 31;
    let jul_day = ((d + e + 114) % 31) + 1;
    let century_shift = (y / 100) - (y / 400) - 2;
    add_days(y, jul_month, jul_day, century_shift)
}

/// Finnish Midsummer Day (Saturday between June 20 and June 26).
fn fi_midsummer_day(y: i32) -> (i32, i32, i32) {
    for d in 20..=26 {
        if weekday_sun0(y, 6, d) == 6 {
            return (y, 6, d);
        }
    }
    (y, 6, 20)
}

/// Finnish All Saints' Day (Saturday between Oct 31 and Nov 6).
fn fi_all_saints_day(y: i32) -> (i32, i32, i32) {
    for delta in 0..7 {
        let (yy, mm, dd) = add_days(y, 10, 31, delta);
        if weekday_sun0(yy, mm, dd) == 6 {
            return (yy, mm, dd);
        }
    }
    (y, 11, 1)
}

fn push_holiday(
    list: &mut Vec<HolidayEntry>,
    target_month: i32,
    (hy, hm, hd): (i32, i32, i32),
    target_year: i32,
    ua: bool,
    fi: bool,
    name: &'static str,
) {
    if hy != target_year || hm != target_month {
        return;
    }
    if let Some(existing) = list.iter_mut().find(|e| e.day == hd && e.name == name) {
        existing.ua |= ua;
        existing.fi |= fi;
        return;
    }
    list.push(HolidayEntry {
        day: hd,
        ua,
        fi,
        name,
    });
}

fn holidays_for_month(year: i32, month: i32, lang: Lang) -> Vec<HolidayEntry> {
    let mut out = Vec::new();
    let p = |en: &'static str, uk: &'static str, pl: &'static str, de: &'static str, fr: &'static str| {
        pick(lang, en, uk, pl, de, fr)
    };

    // Shared & Fixed Ukrainian public holidays (Law № 3258-IX / Revised Julian calendar)
    push_holiday(&mut out, month, (year, 1, 1), year, true, true,
        p("New Year's Day", "Новий рік", "Nowy Rok", "Neujahr", "Jour de l'An"));
    push_holiday(&mut out, month, (year, 1, 6), year, false, true,
        p("Epiphany", "Богоявлення", "Święto Trzech Króli", "Heilige Drei Könige", "Épiphanie"));
    push_holiday(&mut out, month, (year, 3, 8), year, true, false,
        p("Women's Day", "Міжн. жіночий день", "Dzień Kobiet", "Frauentag", "Journée des femmes"));
    push_holiday(&mut out, month, (year, 5, 1), year, true, true,
        p("Labour Day / Vappu", "День праці / Vappu", "Święto Pracy / Vappu", "Tag der Arbeit / Vappu", "Fête du Travail / Vappu"));
    push_holiday(&mut out, month, (year, 5, 8), year, true, false,
        p("Remembrance & Victory", "День пам’яті та перемоги", "Dzień Pamięci", "Tag des Gedenkens", "Mémoire et Victoire"));
    push_holiday(&mut out, month, (year, 6, 28), year, true, false,
        p("Constitution Day (UA)", "День Конституції", "Dzień Konstytucji UA", "Verfassungstag UA", "Constitution (UA)"));
    push_holiday(&mut out, month, (year, 7, 15), year, true, false,
        p("Ukrainian Statehood", "День Державності", "Państwowość UA", "Staatlichkeitstag UA", "État ukrainien"));
    push_holiday(&mut out, month, (year, 8, 24), year, true, false,
        p("Independence Day (UA)", "День Незалежності", "Niepodległość UA", "Unabhängigkeitstag UA", "Indépendance (UA)"));
    push_holiday(&mut out, month, (year, 10, 1), year, true, false,
        p("Defenders Day", "День захисників", "Dzień Obrońców UA", "Tag der Verteidiger", "Défenseurs (UA)"));
    push_holiday(&mut out, month, (year, 12, 6), year, false, true,
        p("Independence Day (FI)", "День незалежності FI", "Niepodległość FI", "Unabhängigkeitstag FI", "Indépendance (FI)"));
    push_holiday(&mut out, month, (year, 12, 24), year, false, true,
        p("Christmas Eve", "Святвечір", "Wigilia", "Heiligabend", "Réveillon de Noël"));
    push_holiday(&mut out, month, (year, 12, 25), year, true, true,
        p("Christmas Day", "Різдво Христове", "Boże Narodzenie", "Weihnachtstag", "Noël"));
    push_holiday(&mut out, month, (year, 12, 26), year, false, true,
        p("St. Stephen's Day", "День Св. Стефана", "Drugi dzień Świąt", "2. Weihnachtstag", "Saint-Étienne"));

    // Movable Finnish holidays (Gregorian Easter + Midsummer + All Saints' Day)
    let (ge_y, ge_m, ge_d) = gregorian_easter(year);
    push_holiday(&mut out, month, add_days(ge_y, ge_m, ge_d, -2), year, false, true,
        p("Good Friday", "Страсна п’ятниця", "Wielki Piątek", "Karfreitag", "Vendredi saint"));
    push_holiday(&mut out, month, (ge_y, ge_m, ge_d), year, false, true,
        p("Easter Sunday", "Великдень", "Wielkanoc", "Ostersonntag", "Pâques"));
    push_holiday(&mut out, month, add_days(ge_y, ge_m, ge_d, 1), year, false, true,
        p("Easter Monday", "Великодній понеділок", "Poniedz. Wielkanocny", "Ostermontag", "Lundi de Pâques"));
    push_holiday(&mut out, month, add_days(ge_y, ge_m, ge_d, 39), year, false, true,
        p("Ascension Day", "Вознесіння", "Wniebowstąpienie", "Christi Himmelfahrt", "Ascension"));
    push_holiday(&mut out, month, add_days(ge_y, ge_m, ge_d, 49), year, false, true,
        p("Pentecost", "П’ятидесятниця", "Zesłanie Ducha Św.", "Pfingstsonntag", "Pentecôte"));

    let (ms_y, ms_m, ms_d) = fi_midsummer_day(year);
    push_holiday(&mut out, month, add_days(ms_y, ms_m, ms_d, -1), year, false, true,
        p("Midsummer Eve", "Переддень Івана Купала", "Wigilia Midsummer", "Mittsommerabend", "Veille de la Saint-Jean"));
    push_holiday(&mut out, month, (ms_y, ms_m, ms_d), year, false, true,
        p("Midsummer Day", "Івана Купала (Juhannus)", "Midsummer", "Mittsommertag", "Saint-Jean"));
    push_holiday(&mut out, month, fi_all_saints_day(year), year, false, true,
        p("All Saints' Day", "День усіх святих", "Wszystkich Świętych", "Allerheiligen", "Toussaint"));

    // Movable Ukrainian holidays (Orthodox Easter + Trinity)
    let (oe_y, oe_m, oe_d) = orthodox_easter(year);
    push_holiday(&mut out, month, (oe_y, oe_m, oe_d), year, true, false,
        p("Easter Sunday", "Великдень", "Wielkanoc", "Ostersonntag", "Pâques"));
    push_holiday(&mut out, month, add_days(oe_y, oe_m, oe_d, 49), year, true, false,
        p("Trinity (Pentecost)", "Трійця", "Trójca Święta", "Pfingsten", "Pentecôte"));

    out.sort_by_key(|e| (e.day, !e.ua, !e.fi));
    out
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

enum WeatherOverride {
    Coords(f64, f64, String),
    CityOnly(String),
}

fn read_weather_override() -> Option<WeatherOverride> {
    let text = fs::read_to_string(weather_conf_path()).ok()?;
    let mut lat = None;
    let mut lon = None;
    let mut city = String::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            match k.trim() {
                "lat" => lat = v.trim().parse::<f64>().ok(),
                "lon" => lon = v.trim().parse::<f64>().ok(),
                "city" => city = v.trim().to_string(),
                _ => {}
            }
        }
    }
    if let (Some(la), Some(lo)) = (lat, lon) {
        let name = if city.is_empty() {
            "Local".to_string()
        } else {
            city
        };
        return Some(WeatherOverride::Coords(la, lo, name));
    }
    if !city.is_empty() {
        return Some(WeatherOverride::CityOnly(city));
    }
    None
}

fn weather_conf_snapshot() -> String {
    fs::read_to_string(weather_conf_path()).unwrap_or_default()
}

fn lang_code() -> &'static str {
    match neotv_core::i18n::current_lang() {
        Lang::Uk => "uk",
        Lang::Pl => "pl",
        Lang::De => "de",
        Lang::Fr => "fr",
        Lang::En => "en",
    }
}

fn percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn curl_json_timeout(url: &str, timeout_secs: u32) -> Option<Value> {
    let t = timeout_secs.to_string();
    let out = Command::new("curl")
        .args(["-fsSL", "--max-time", &t, "-A", USER_AGENT, url])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

fn parse_coord(v: Option<&Value>) -> Option<f64> {
    let val = v?;
    val.as_f64()
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        .filter(|n| n.is_finite())
}

fn valid_geo(la: f64, lo: f64, city: &str) -> Option<(f64, f64, String)> {
    let c = city.trim();
    if c.is_empty() || (la.abs() <= 0.001 && lo.abs() <= 0.001) {
        return None;
    }
    if !(-90.0..=90.0).contains(&la) || !(-180.0..=180.0).contains(&lo) {
        return None;
    }
    Some((la, lo, c.to_string()))
}

fn geocode_city(city: &str, lang: &str) -> Option<(f64, f64, String)> {
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language={lang}&format=json",
        percent_encode(city)
    );
    let json = curl_json_timeout(&url, 6)?;
    let first = json.get("results")?.as_array()?.first()?;
    let la = parse_coord(first.get("latitude"))?;
    let lo = parse_coord(first.get("longitude"))?;
    let name = first
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(city);
    valid_geo(la, lo, name)
}

fn detect_ip_location(lang: &str) -> Option<(f64, f64, String)> {
    // 1. ip-api.com (high ISP-level city accuracy across Europe/Ukraine/Poland)
    let ip_api_url = format!(
        "http://ip-api.com/json/?fields=status,city,lat,lon,timezone&lang={lang}"
    );
    if let Some(geo) = curl_json_timeout(&ip_api_url, 5)
        && geo.get("status").and_then(Value::as_str) == Some("success")
        && let (Some(la), Some(lo), Some(city)) = (
            parse_coord(geo.get("lat")),
            parse_coord(geo.get("lon")),
            geo.get("city").and_then(Value::as_str),
        )
        && let Some(res) = valid_geo(la, lo, city)
    {
        return Some(res);
    }

    // 2. ipapi.co
    if let Some(geo) = curl_json_timeout("https://ipapi.co/json/", 5)
        && let (Some(la), Some(lo), Some(city)) = (
            parse_coord(geo.get("latitude")),
            parse_coord(geo.get("longitude")),
            geo.get("city").and_then(Value::as_str),
        )
        && let Some(res) = valid_geo(la, lo, city)
    {
        return Some(res);
    }

    // 3. geojs.io (coordinates returned as strings)
    if let Some(geo) = curl_json_timeout("https://get.geojs.io/v1/ip/geo.json", 5)
        && let (Some(la), Some(lo), Some(city)) = (
            parse_coord(geo.get("latitude")),
            parse_coord(geo.get("longitude")),
            geo.get("city").and_then(Value::as_str),
        )
        && let Some(res) = valid_geo(la, lo, city)
    {
        return Some(res);
    }

    // 4. ipwho.is
    if let Some(geo) = curl_json_timeout("https://ipwho.is/", 5)
        && geo.get("success").and_then(Value::as_bool).unwrap_or(true)
        && let (Some(la), Some(lo), Some(city)) = (
            parse_coord(geo.get("latitude")),
            parse_coord(geo.get("longitude")),
            geo.get("city").and_then(Value::as_str),
        )
        && let Some(res) = valid_geo(la, lo, city)
    {
        return Some(res);
    }

    None
}

fn infer_location_from_tz() -> (f64, f64, String) {
    let tz = fs::read_link("/etc/localtime")
        .ok()
        .and_then(|p| p.to_str().map(ToString::to_string))
        .and_then(|s| s.split("zoneinfo/").nth(1).map(ToString::to_string))
        .or_else(|| std::env::var("TZ").ok())
        .unwrap_or_default();
    match tz.trim() {
        "Europe/Warsaw" => (52.2297, 21.0122, "Warsaw".to_string()),
        "Europe/Berlin" => (52.5200, 13.4050, "Berlin".to_string()),
        "Europe/Paris" => (48.8566, 2.3522, "Paris".to_string()),
        "Europe/London" => (51.5072, -0.1276, "London".to_string()),
        "Europe/Prague" => (50.0755, 14.4378, "Prague".to_string()),
        "Europe/Budapest" => (47.4979, 19.0402, "Budapest".to_string()),
        "Europe/Bucharest" => (44.4268, 26.1025, "Bucharest".to_string()),
        "Europe/Stockholm" => (59.3293, 18.0686, "Stockholm".to_string()),
        "Europe/Helsinki" => (60.1699, 24.9384, "Helsinki".to_string()),
        "America/New_York" => (40.7128, -74.0060, "New York".to_string()),
        _ => (50.4501, 30.5234, "Kyiv".to_string()),
    }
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
    let lang = lang_code();
    let (lat, lon, city) = match read_weather_override() {
        Some(WeatherOverride::Coords(la, lo, c)) => (la, lo, c),
        Some(WeatherOverride::CityOnly(c)) => geocode_city(&c, lang)
            .or_else(|| detect_ip_location(lang))
            .unwrap_or_else(infer_location_from_tz),
        None => detect_ip_location(lang).unwrap_or_else(infer_location_from_tz),
    };

    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,weather_code,is_day&timezone=auto"
    );
    let data = curl_json_timeout(&url, 8)?;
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
        .spawn(move || {
            let mut last_conf = weather_conf_snapshot();
            let mut next_fetch = std::time::Instant::now();
            loop {
                let cur_conf = weather_conf_snapshot();
                let conf_changed = cur_conf != last_conf;
                if conf_changed {
                    last_conf = cur_conf;
                    next_fetch = std::time::Instant::now();
                }

                if std::time::Instant::now() >= next_fetch {
                    if let Some(data) = fetch_weather() {
                        if tx.send(data).is_err() {
                            break;
                        }
                        next_fetch =
                            std::time::Instant::now() + Duration::from_secs(WEATHER_REFRESH_SECS);
                    } else {
                        next_fetch =
                            std::time::Instant::now() + Duration::from_secs(WEATHER_RETRY_SECS);
                    }
                }
                thread::sleep(Duration::from_secs(WEATHER_POLL_SECS));
            }
        })
        .ok();
    rx
}
