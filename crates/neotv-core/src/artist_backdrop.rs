// Ported from EON-music for NeoTV:
// GPU-accelerated full-bleed Artist/Movie Backdrop with:
//   - Rotating gallery of up to 20 photos (8.5s per slide)
//   - Silky 1.4s cubic crossfade between photos (zero black dip)
//   - Living Ken Burns motion while active (slow zoom-in on even slides,
//     slow zoom-out on odd slides + subtle pan); pauses cleanly when paused.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use gtk4::{gdk, gio, glib, graphene, gsk, prelude::*, subclass::prelude::*};

const MAX_BACKDROP_PHOTOS: usize = 24;
const SLIDE_DURATION_SECS: f64 = 8.5;
const CROSSFADE_SECS: f64 = 1.4;
const ZOOM_MIN: f64 = 1.00;
const ZOOM_MAX: f64 = 1.11;

fn read_backdrop_shuffle_pref() -> bool {
    let cfg_home = std::env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let h = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
            PathBuf::from(h).join(".config")
        });
    let Ok(text) = std::fs::read_to_string(cfg_home.join("neotv").join("metadata.conf")) else {
        return false;
    };
    for raw in text.lines() {
        if let Some((k, v)) = raw.trim().split_once('=')
            && k.trim() == "backdrop_order"
        {
            return matches!(v.trim().to_ascii_lowercase().as_str(), "random" | "shuffle");
        }
    }
    false
}

#[derive(Clone)]
struct SlideTex {
    path: PathBuf,
    tex: gdk::Texture,
}

fn ease_in_out_cubic(t: f64) -> f64 {
    let x = t.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        1.0 - (-2.0 * x + 2.0).powi(3) / 2.0
    }
}

fn draw_cover_ken_burns(
    snapshot: &gtk4::Snapshot,
    tex: &gdk::Texture,
    w: f64,
    h: f64,
    slide_elapsed: f64,
    slide_seed: usize,
    opacity: f64,
    ken_burns: bool,
) {
    if opacity <= 0.002 || w <= 1.0 || h <= 1.0 {
        return;
    }

    let (scale, dx, dy) = if ken_burns {
        let progress = (slide_elapsed / SLIDE_DURATION_SECS).clamp(0.0, 1.0);
        let smooth_p = 0.5 - 0.5 * (std::f64::consts::PI * progress).cos();

        let zoom_in = slide_seed.is_multiple_of(2);
        let scale = if zoom_in {
            ZOOM_MIN + (ZOOM_MAX - ZOOM_MIN) * smooth_p
        } else {
            ZOOM_MAX - (ZOOM_MAX - ZOOM_MIN) * smooth_p
        };

        let pan_dir_x = if (slide_seed / 2).is_multiple_of(2) {
            1.0
        } else {
            -1.0
        };
        let pan_dir_y = if slide_seed.is_multiple_of(3) {
            -1.0
        } else {
            1.0
        };
        let max_pan_x = (scale - 1.0) * w * 0.28;
        let max_pan_y = (scale - 1.0) * h * 0.22;
        let dx = (smooth_p - 0.5) * 2.0 * max_pan_x * pan_dir_x;
        let dy = (smooth_p - 0.5) * 2.0 * max_pan_y * pan_dir_y;
        (scale, dx, dy)
    } else {
        (1.0, 0.0, 0.0)
    };

    let tw = tex.width() as f64;
    let th = tex.height() as f64;
    if tw <= 0.0 || th <= 0.0 {
        return;
    }
    let cover_scale = (w / tw).max(h / th) * scale;
    let draw_w = tw * cover_scale;
    let draw_h = th * cover_scale;
    let x = (w - draw_w) * 0.5 + dx;
    let y = (h - draw_h) * 0.5 + dy;

    snapshot.save();
    if opacity < 0.999 {
        snapshot.push_opacity(opacity);
    }
    snapshot.append_scaled_texture(
        tex,
        gsk::ScalingFilter::Trilinear,
        &graphene::Rect::new(x as f32, y as f32, draw_w as f32, draw_h as f32),
    );
    if opacity < 0.999 {
        snapshot.pop();
    }
    snapshot.restore();
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ArtistBackdrop {
        pub(super) gallery: RefCell<Vec<SlideTex>>,
        pub curr_idx: Cell<usize>,
        pub curr_seed: Cell<usize>,
        pub curr_elapsed: Cell<f64>,
        pub prev_tex: RefCell<Option<(gdk::Texture, f64, usize)>>,
        pub crossfade_t: Cell<f64>,
        pub crossfade_secs: Cell<f64>,
        pub overall_opacity: Cell<f64>,
        pub playing: Cell<bool>,
        pub shuffle: Cell<bool>,
        pub rng_state: Cell<u64>,
        pub last_frame_us: Cell<Option<i64>>,
        pub tick_id: RefCell<Option<gtk4::TickCallbackId>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ArtistBackdrop {
        const NAME: &'static str = "NeoTvArtistBackdrop";
        type Type = super::ArtistBackdrop;
        type ParentType = gtk4::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("artistbackdrop");
        }
    }

    impl ObjectImpl for ArtistBackdrop {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().set_overflow(gtk4::Overflow::Hidden);
            self.obj().set_can_target(false);
            self.crossfade_t.set(1.0);
            self.crossfade_secs.set(CROSSFADE_SECS);
            self.shuffle.set(read_backdrop_shuffle_pref());
            self.rng_state.set(0x9E37_79B9_7F4A_7C15);
        }

        fn dispose(&self) {
            if let Some(id) = self.tick_id.borrow_mut().take() {
                id.remove();
            }
        }
    }

    impl WidgetImpl for ArtistBackdrop {
        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let widget = self.obj();
            let w = widget.width() as f64;
            let h = widget.height() as f64;
            if w <= 1.0 || h <= 1.0 {
                return;
            }

            let overall = self.overall_opacity.get();
            if overall <= 0.002 {
                return;
            }

            let gallery = self.gallery.borrow();
            let curr = gallery.get(self.curr_idx.get()).map(|s| s.tex.clone());
            drop(gallery);

            let cf = ease_in_out_cubic(self.crossfade_t.get());

            let playing = self.playing.get();

            snapshot.push_clip(&graphene::Rect::new(0.0, 0.0, w as f32, h as f32));

            if let Some((ref prev_tex, prev_elapsed, prev_seed)) = *self.prev_tex.borrow() {
                let prev_alpha = overall * (1.0 - cf);
                draw_cover_ken_burns(
                    snapshot,
                    prev_tex,
                    w,
                    h,
                    prev_elapsed,
                    prev_seed,
                    prev_alpha,
                    playing,
                );
            }

            if let Some(ref curr_tex) = curr {
                let curr_alpha = overall * cf;
                draw_cover_ken_burns(
                    snapshot,
                    curr_tex,
                    w,
                    h,
                    self.curr_elapsed.get(),
                    self.curr_seed.get(),
                    curr_alpha,
                    playing,
                );
            }

            snapshot.pop();
        }
    }
}

glib::wrapper! {
    pub struct ArtistBackdrop(ObjectSubclass<imp::ArtistBackdrop>)
        @extends gtk4::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk4::Accessible,
                    gtk4::Buildable, gtk4::ConstraintTarget;
}

impl Default for ArtistBackdrop {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl ArtistBackdrop {
    pub fn gallery_len(&self) -> usize {
        self.imp().gallery.borrow().len()
    }

    pub fn set_crossfade_secs(&self, secs: f64) {
        self.imp().crossfade_secs.set(secs.clamp(0.15, 3.0));
    }

    pub fn set_shuffle(&self, shuffle: bool) {
        self.imp().shuffle.set(shuffle);
    }

    pub fn set_playing(&self, playing: bool) {
        let imp = self.imp();
        if imp.playing.replace(playing) != playing {
            imp.last_frame_us.set(None);
            if playing {
                self.ensure_tick();
            } else {
                self.maybe_stop_tick();
            }
            self.queue_draw();
        }
    }

    pub fn set_first_photo(&self, path: &Path, is_artist_photo: bool) {
        if let Some(first) = self.imp().gallery.borrow().first()
            && first.path == path
        {
            self.apply_blur_class(is_artist_photo);
            return;
        }
        let Ok(tex) = gdk::Texture::from_filename(path) else {
            return;
        };
        self.set_first_texture(path, tex, is_artist_photo);
    }

    /// Apply a pre-decoded texture (decoded off the GTK main thread) as the first backdrop photo.
    pub fn set_first_texture(&self, path: &Path, tex: gdk::Texture, is_artist_photo: bool) {
        let imp = self.imp();

        if let Some(first) = imp.gallery.borrow().first()
            && first.path == path
        {
            self.apply_blur_class(is_artist_photo);
            return;
        }

        let prev = {
            let g = imp.gallery.borrow();
            g.get(imp.curr_idx.get()).map(|s| {
                (
                    s.tex.clone(),
                    imp.curr_elapsed.get(),
                    imp.curr_seed.get(),
                )
            })
        };
        *imp.prev_tex.borrow_mut() = prev;

        {
            let mut g = imp.gallery.borrow_mut();
            g.clear();
            g.push(SlideTex {
                path: path.to_path_buf(),
                tex,
            });
        }
        imp.curr_idx.set(0);
        imp.curr_seed.set(imp.curr_seed.get().wrapping_add(1));
        imp.curr_elapsed.set(0.0);
        imp.crossfade_t.set(0.0);
        imp.overall_opacity.set(1.0);
        imp.last_frame_us.set(None);

        self.apply_blur_class(is_artist_photo);
        self.ensure_tick();
        self.queue_draw();
    }

    pub fn push_gallery_photo(&self, path: &Path) {
        {
            let g = self.imp().gallery.borrow();
            if g.len() >= MAX_BACKDROP_PHOTOS || g.iter().any(|s| s.path == path) {
                return;
            }
        }
        let Ok(tex) = gdk::Texture::from_filename(path) else {
            return;
        };
        self.push_gallery_texture(path, tex);
    }

    /// Append a pre-decoded texture (decoded off the GTK main thread) to the rotating gallery.
    pub fn push_gallery_texture(&self, path: &Path, tex: gdk::Texture) {
        let imp = self.imp();
        {
            let g = imp.gallery.borrow();
            if g.len() >= MAX_BACKDROP_PHOTOS || g.iter().any(|s| s.path == path) {
                return;
            }
        }
        imp.gallery.borrow_mut().push(SlideTex {
            path: path.to_path_buf(),
            tex,
        });
        if imp.playing.get() {
            self.ensure_tick();
        }
    }

    #[allow(dead_code)]
    pub fn clear(&self) {
        let imp = self.imp();
        imp.gallery.borrow_mut().clear();
        *imp.prev_tex.borrow_mut() = None;
        imp.curr_idx.set(0);
        imp.curr_elapsed.set(0.0);
        imp.crossfade_t.set(1.0);
        imp.overall_opacity.set(0.0);
        self.remove_css_class("is-fallback-blur");
        self.maybe_stop_tick();
        self.queue_draw();
    }

    fn apply_blur_class(&self, is_artist_photo: bool) {
        if is_artist_photo {
            self.remove_css_class("is-fallback-blur");
        } else {
            self.add_css_class("is-fallback-blur");
        }
    }

    fn needs_tick(&self) -> bool {
        let imp = self.imp();
        let has_photos = !imp.gallery.borrow().is_empty();
        let in_crossfade = imp.crossfade_t.get() < 1.0;
        in_crossfade || (has_photos && imp.playing.get())
    }

    fn maybe_stop_tick(&self) {
        if !self.needs_tick() {
            if let Some(id) = self.imp().tick_id.borrow_mut().take() {
                id.remove();
            }
            self.imp().last_frame_us.set(None);
        }
    }

    fn ensure_tick(&self) {
        if !self.needs_tick() || self.imp().tick_id.borrow().is_some() {
            return;
        }
        let id = self.add_tick_callback(|widget, clock| {
            let imp = widget.imp();
            let now = clock.frame_time();
            let dt = match imp.last_frame_us.replace(Some(now)) {
                Some(prev) => ((now - prev) as f64 / 1_000_000.0).clamp(0.0, 0.1),
                None => 0.016,
            };

            let cf = imp.crossfade_t.get();
            if cf < 1.0 {
                let dur = imp.crossfade_secs.get().max(0.15);
                let next_cf = (cf + dt / dur).min(1.0);
                imp.crossfade_t.set(next_cf);
                if next_cf >= 1.0 {
                    *imp.prev_tex.borrow_mut() = None;
                } else if let Some((_, ref mut prev_el, _)) = *imp.prev_tex.borrow_mut()
                    && imp.playing.get()
                {
                    *prev_el += dt;
                }
            }

            if imp.playing.get() {
                let len = imp.gallery.borrow().len();
                if len > 0 {
                    let next_el = imp.curr_elapsed.get() + dt;
                    if next_el >= SLIDE_DURATION_SECS {
                        if len > 1 {
                            let old_idx = imp.curr_idx.get();
                            let new_idx = if imp.shuffle.get() {
                                let mut x = imp.rng_state.get();
                                if x == 0 {
                                    x = 0x9E37_79B9_7F4A_7C15;
                                }
                                x ^= x << 13;
                                x ^= x >> 7;
                                x ^= x << 17;
                                imp.rng_state.set(x);
                                let step = 1 + ((x as usize) % (len - 1));
                                (old_idx + step) % len
                            } else {
                                (old_idx + 1) % len
                            };
                            let prev = imp
                                .gallery
                                .borrow()
                                .get(old_idx)
                                .map(|s| (s.tex.clone(), next_el, imp.curr_seed.get()));
                            *imp.prev_tex.borrow_mut() = prev;
                            imp.curr_idx.set(new_idx);
                            imp.curr_seed.set(imp.curr_seed.get().wrapping_add(1));
                            imp.curr_elapsed.set(0.0);
                            imp.crossfade_t.set(0.0);
                        } else {
                            imp.curr_seed.set(imp.curr_seed.get().wrapping_add(1));
                            imp.curr_elapsed.set(0.0);
                        }
                    } else {
                        imp.curr_elapsed.set(next_el);
                    }
                }
            }

            widget.queue_draw();

            if widget.needs_tick() {
                glib::ControlFlow::Continue
            } else {
                imp.tick_id.borrow_mut().take();
                imp.last_frame_us.set(None);
                glib::ControlFlow::Break
            }
        });
        *self.imp().tick_id.borrow_mut() = Some(id);
    }
}
