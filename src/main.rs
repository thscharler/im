// #![windows_subsystem = "windows"]

use crate::image::Images;
use ::image::imageops::{FilterType, resize};
use ::image::{ImageReader, RgbaImage};
use anyhow::{Error, anyhow};
use crossterm::event::Event;
use dirs::config_dir;
use ini::Ini;
use log::error;
use rat_salsa_wgpu::event::{CompositeWindowEvent, WindowEventState, winit_to_crossterm_event};
use rat_salsa_wgpu::poll::{PollTasks, PollTimers};
use rat_salsa_wgpu::timer::TimeOut;
use rat_salsa_wgpu::{Control, RunConfig, SalsaAppContext, SalsaContext, WindowBounds, run_tui};
use rat_theme4::theme::SalsaTheme;
use rat_theme4::{StyleName, WidgetStyle, create_salsa_theme, salsa_themes};
use rat_wgpu::font::installed_mono_fonts;
use rat_wgpu::image::ImageFit;
use rat_wgpu::postprocessor::crt::{CrtPostProcessorBuilder, CrtSettings};
use rat_wgpu::postprocessor::default::{DefaultPostProcessor, DefaultPostProcessorBuilder};
use rat_widget::event::{Dialog, HandleEvent, Regular, TextOutcome, ct_event, event_flow};
use rat_widget::focus::{FocusBuilder, FocusFlag, HasFocus, Navigation};
use rat_widget::msgdialog::MsgDialogState;
use rat_widget::text::clipboard::cli::setup_cli_clipboard;
use rat_widget::text::{HasScreenCursor, TextStyle};
use rat_widget::textarea::{TextArea, TextAreaState};
use rat_widget::toolbar::{Toolbar, ToolbarOutcome, ToolbarState};
use ratatui::backend::Backend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Style};
use ratatui::widgets::StatefulWidget;
use std::any::Any;
use std::cell::Cell;
use std::fs;
use std::fs::{create_dir_all, read_to_string};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::str::FromStr;
use winit::event::WindowEvent;
use winit::window;

fn main() -> Result<(), Error> {
    setup_logging()?;
    setup_cli_clipboard();

    let cfg = Cfg::load()?;
    let theme = create_salsa_theme(&cfg.theme);
    let mut global = GlobalState {
        ctx: Default::default(),
        cfg,
        theme,
    };
    let mut state = Scenery::default();

    let mut run_config = RunConfig::new()?
        .poll(PollTimers::new())
        .poll(PollTasks::new(2))
        .backends("vulkan")
        .window_title("im");
    if let Some(window) = global.cfg.window {
        run_config = run_config.window_bounds(window);
    }

    run_tui(
        init,
        render,
        event,
        error,
        &mut global,
        &mut state,
        run_config,
    )?;

    Cfg::store(&global)?;

    Ok(())
}

pub struct Cfg {
    pub theme: String,
    pub font: String,
    pub font_size: u32,
    pub window: Option<WindowBounds>,
}

impl Default for Cfg {
    fn default() -> Self {
        Self {
            theme: "Imperial".to_string(),
            font: "".to_string(),
            font_size: 20,
            window: None,
        }
    }
}

impl Cfg {
    pub fn load() -> Result<Cfg, Error> {
        if let Some(config) = config_dir() {
            let config = config.join("im").join("im.ini");
            if config.exists() {
                let ini = Ini::load_from_file(config)?;
                let sec = ini.general_section();

                let theme = sec.get("theme").unwrap_or("Imperial");

                let font = sec.get("font").unwrap_or("").trim().to_string();
                let font_size = sec.get("font-size").unwrap_or("20").parse().unwrap_or(20);
                let window = sec.get("window").unwrap_or("").parse::<WindowBounds>().ok();

                Ok(Cfg {
                    theme: theme.into(),
                    font,
                    font_size,
                    window,
                })
            } else {
                Ok(Cfg::default())
            }
        } else {
            Ok(Cfg::default())
        }
    }

    pub fn store(ctx: &GlobalState) -> Result<(), Error> {
        if let Some(config_root) = config_dir() {
            let config_dir = config_root.join("im");
            if !config_dir.exists() {
                create_dir_all(&config_dir)?;
            }

            let config = config_dir.join("im.ini");
            let mut ini = Ini::new();
            let mut sec = ini.with_general_section();
            sec.set("theme", ctx.theme.name());
            sec.set("font", ctx.font_family());
            sec.set("font-size", ctx.font_size().to_string());
            sec.set("window", ctx.window_bounds().to_string());

            ini.write_to_file(config)?;

            Ok(())
        } else {
            Err(anyhow!("Can't save cfg."))
        }
    }
}

pub struct GlobalState {
    pub ctx: SalsaAppContext<ImEvent, Error>,
    pub cfg: Cfg,
    pub theme: SalsaTheme,
}

impl SalsaContext<ImEvent, Error> for GlobalState {
    fn set_salsa_ctx(&mut self, app_ctx: SalsaAppContext<ImEvent, Error>) {
        self.ctx = app_ctx;
    }

    #[inline]
    fn salsa_ctx(&self) -> &SalsaAppContext<ImEvent, Error> {
        &self.ctx
    }
}

pub enum ImEvent {
    Noop,
    Event(Event),
    Winit(CompositeWindowEvent),
    AddImage(Cell<(String, Color, PathBuf, RgbaImage)>),
    TextColor,
    TimeOut(TimeOut),
}

impl From<TimeOut> for ImEvent {
    fn from(value: TimeOut) -> Self {
        ImEvent::TimeOut(value)
    }
}

impl TryFrom<(&WindowEvent, &WindowEventState)> for ImEvent {
    type Error = ();

    fn try_from(event: (&WindowEvent, &WindowEventState)) -> Result<Self, Self::Error> {
        winit_to_crossterm_event(event).map_or_else(
            |_| Ok(ImEvent::Winit(event.into())),
            |v| Ok(ImEvent::Event(v)),
        )
    }
}

impl From<Event> for ImEvent {
    fn from(value: Event) -> Self {
        ImEvent::Event(value)
    }
}

impl From<CompositeWindowEvent> for ImEvent {
    fn from(value: CompositeWindowEvent) -> Self {
        ImEvent::Winit(value)
    }
}

#[derive(Debug)]
pub struct Scenery {
    pub hide_tools: bool,
    pub tools: ToolbarState,
    pub text_overlay: TextAreaState,
    pub images: Images,
    pub error_dlg: MsgDialogState,
    pub full: bool,
    pub crt: bool,
    pub scale: bool,
}

impl Default for Scenery {
    fn default() -> Self {
        Self {
            hide_tools: Default::default(),
            tools: ToolbarState::default(),
            text_overlay: TextAreaState::named("text"),
            images: Images::named("images"),
            error_dlg: Default::default(),
            full: Default::default(),
            crt: Default::default(),
            scale: Default::default(),
        }
    }
}

impl HasFocus for Scenery {
    fn build(&self, builder: &mut FocusBuilder) {
        builder.widget(&self.images);
        builder.widget_navigate(&self.text_overlay, Navigation::Regular);
    }

    fn focus(&self) -> FocusFlag {
        unimplemented!()
    }

    fn area(&self) -> Rect {
        unimplemented!()
    }
}

pub fn init(state: &mut Scenery, ctx: &mut GlobalState) -> Result<(), Error> {
    ctx.set_focus(FocusBuilder::build_for(state));
    ctx.focus().first();

    image::init(&mut state.images, ctx)?;

    Ok(())
}

pub fn render(
    area: Rect,
    buf: &mut Buffer,
    state: &mut Scenery,
    ctx: &mut GlobalState,
) -> Result<(), Error> {
    let l0 = if state.hide_tools {
        Rc::new([Rect::default(), area])
    } else {
        Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).split(area)
    };

    let style = ctx.theme.style_style(Style::CONTAINER_BASE);
    ctx.set_bg_color(style.bg.unwrap_or_default());
    ctx.set_fg_color(style.fg.unwrap_or_default());
    buf.set_style(area, style);

    image::render(l0[1], buf, &mut state.images, ctx)?;

    if !state.images.tile {
        let mut txt_style: TextStyle = ctx.theme.style(WidgetStyle::TEXTVIEW);
        txt_style.style.fg = Some(state.images.text_color());
        txt_style.style.bg = None;
        let txt_area = l0[1].inner(Margin::new(1, 1));
        TextArea::new()
            .styles(txt_style)
            .render(txt_area, buf, &mut state.text_overlay);

        ctx.set_screen_cursor(state.text_overlay.screen_cursor());
    }

    let tool_popup = if !state.hide_tools {
        let (tool, tool_popup) = Toolbar::new()
            .styles(ctx.theme.style(WidgetStyle::TOOLBAR))
            .text(format!(
                "{:^7}",
                format!(
                    "{}/{}",
                    state.images.idx.unwrap_or_default() + 1,
                    state.images.images.len()
                )
            ))
            .button("", " \u{2B05} ")
            .button("", " \u{27A1} ")
            .button("", " TT ")
            .button("", " \u{1F000} ")
            .gap(" ")
            .button("", " -- ")
            .button("", " \u{25B6} ")
            .button("", " ++ ")
            .gap("  ")
            .button("", " \u{2716} ")
            .button("", " \u{2716}\u{2716} ")
            .gap(" ")
            .button("", " \u{25C0} ")
            .button("", " \u{25B6} ")
            .into_widgets(l0[0], &mut state.tools);
        tool.render(l0[0], buf, &mut state.tools);
        Some(tool_popup)
    } else {
        None
    };

    if let Some(tool_popup) = tool_popup {
        tool_popup.render(l0[0], buf, &mut state.tools);
    }

    Ok(())
}

pub fn event(
    event: &ImEvent,
    state: &mut Scenery,
    ctx: &mut GlobalState,
) -> Result<Control<ImEvent>, Error> {
    if let ImEvent::Event(event) = event {
        match event {
            ct_event!(resized) => {
                event_flow!(Control::Changed)
            }
            ct_event!(key press CONTROL-'q') => event_flow!(Control::Quit),
            ct_event!(keycode press F(1)) => event_flow!(flip_text(state, ctx)?),

            ct_event!(keycode press F(8)) => event_flow!(next_theme(ctx)?),
            ct_event!(keycode press SHIFT-F(8)) => event_flow!(prev_theme(ctx)?),
            ct_event!(keycode press CONTROL-F(8)) => event_flow!(next_font(ctx)?),

            ct_event!(keycode press F(9)) => event_flow!(flip_scale(state, ctx)?),
            ct_event!(keycode press F(10)) => event_flow!(flip_crt(state, ctx)?),
            ct_event!(keycode press F(11)) => event_flow!(flip_fullscreen(state, ctx)?),
            ct_event!(keycode press F(12)) => event_flow!(flip_tools(state, ctx)?),

            _ => {}
        }

        if state.text_overlay.is_focused() {
            event_flow!(match state.text_overlay.handle(event, Regular) {
                TextOutcome::TextChanged => {
                    let txt = state.text_overlay.value();
                    state.images.set_text(txt.clone());
                    if !txt.is_empty() {
                        if let Some(image_path) = state.images.image_file() {
                            let txt_file = to_txt_path(image_path)?;
                            _ = fs::write(txt_file, txt);
                        }
                    }
                    TextOutcome::TextChanged
                }
                r => r,
            });
        }

        match state.tools.handle(event, Regular) {
            ToolbarOutcome::Pressed(0) => event_flow!({ state.images.prev_img()? }),
            ToolbarOutcome::Pressed(1) => event_flow!({ state.images.next_img()? }),
            ToolbarOutcome::Pressed(2) => event_flow!({ flip_text(state, ctx)? }),
            ToolbarOutcome::Pressed(3) => event_flow!(state.images.flip_tile()?),
            ToolbarOutcome::Pressed(4) => {
                event_flow!({ state.images.decr_duration(ctx)? })
            }
            ToolbarOutcome::Pressed(5) => {
                event_flow!({ state.images.play_pause(ctx)? })
            }
            ToolbarOutcome::Pressed(6) => {
                event_flow!({ state.images.incr_duration(ctx)? })
            }
            ToolbarOutcome::Pressed(7) => event_flow!({ state.images.del_img()? }),
            ToolbarOutcome::Pressed(8) => {
                event_flow!({ state.images.clear_img(ctx)? })
            }
            ToolbarOutcome::Pressed(9) => {
                event_flow!({ state.images.set_image_fit(ImageFit::Fill)? })
            }
            ToolbarOutcome::Pressed(10) => event_flow!({
                let f = match state.images.image_fit() {
                    None => ImageFit::Fill,
                    Some(ImageFit::Fill) => ImageFit::FitStart,
                    Some(ImageFit::FitStart) => ImageFit::FitCenter,
                    Some(ImageFit::FitCenter) => ImageFit::FitEnd,
                    Some(ImageFit::FitEnd) => ImageFit::HorizontalStart,
                    Some(ImageFit::HorizontalStart) => ImageFit::HorizontalCenter,
                    Some(ImageFit::HorizontalCenter) => ImageFit::HorizontalEnd,
                    Some(ImageFit::HorizontalEnd) => ImageFit::VerticalStart,
                    Some(ImageFit::VerticalStart) => ImageFit::VerticalCenter,
                    Some(ImageFit::VerticalCenter) => ImageFit::VerticalEnd,
                    Some(ImageFit::VerticalEnd) => ImageFit::Fill,
                };
                state.images.set_image_fit(f)?
            }),
            ToolbarOutcome::Pressed(11) => event_flow!({
                let f = match state.images.image_fit() {
                    None => ImageFit::Fill,
                    Some(ImageFit::Fill) => ImageFit::VerticalEnd,
                    Some(ImageFit::FitStart) => ImageFit::Fill,
                    Some(ImageFit::FitCenter) => ImageFit::FitStart,
                    Some(ImageFit::FitEnd) => ImageFit::FitCenter,
                    Some(ImageFit::HorizontalStart) => ImageFit::HorizontalStart,
                    Some(ImageFit::HorizontalCenter) => ImageFit::HorizontalCenter,
                    Some(ImageFit::HorizontalEnd) => ImageFit::HorizontalEnd,
                    Some(ImageFit::VerticalStart) => ImageFit::VerticalStart,
                    Some(ImageFit::VerticalCenter) => ImageFit::VerticalCenter,
                    Some(ImageFit::VerticalEnd) => ImageFit::VerticalCenter,
                };
                state.images.set_image_fit(f)?
            }),
            r => event_flow!(r),
        }

        if state.error_dlg.active() {
            event_flow!(state.error_dlg.handle(event, Dialog));
        }
    }

    if let ImEvent::TextColor = event {
        if let Some(image_path) = state.images.image_file() {
            let color_file = to_color_path(image_path)?;
            let color_txt = state.images.text_color().to_string();
            fs::write(color_file, color_txt)?;
        }
    }

    if let ImEvent::Winit(winit) = event {
        match &winit.event {
            WindowEvent::DroppedFile(f) => {
                event_flow!(load_image(f, ctx)?)
            }
            WindowEvent::HoveredFile(_f) => event_flow!({ Control::Continue }),
            WindowEvent::HoveredFileCancelled => event_flow!({ Control::Continue }),
            _ => {}
        }
    }

    event_flow!(match image::event(event, &mut state.images, ctx)? {
        Control::Changed => {
            state.text_overlay.set_text(state.images.text());
            Control::Changed
        }
        r => r,
    });

    Ok(Control::Continue)
}

fn to_txt_path(im: &Path) -> Result<PathBuf, Error> {
    let im = im.to_path_buf();
    let im_name = im
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let txt_path = im
        .parent()
        .map(|v| v.to_path_buf())
        .unwrap_or_default()
        .join("tx");

    create_dir_all(&txt_path)?;

    Ok(txt_path.join(&im_name).with_extension("txt"))
}

fn to_color_path(im: &Path) -> Result<PathBuf, Error> {
    let im = im.to_path_buf();
    let im_name = im
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let txt_path = im
        .parent()
        .map(|v| v.to_path_buf())
        .unwrap_or_default()
        .join("tx");

    create_dir_all(&txt_path)?;

    Ok(txt_path.join(&im_name).with_extension("color"))
}

fn load_image(im: &Path, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
    let im = im.to_path_buf();

    ctx.spawn(move || {
        let txt_path = im
            .parent()
            .map(|v| v.to_path_buf())
            .unwrap_or_default()
            .join("tx");
        create_dir_all(&txt_path)?;
        let txt_file = to_txt_path(&im)?;
        let color_file = to_color_path(&im)?;

        let txt_str = read_to_string(&txt_file).unwrap_or_default();
        let txt_color_str = read_to_string(&color_file).unwrap_or_default();
        let txt_color = Color::from_str(&txt_color_str).unwrap_or_default();

        let image = ImageReader::open(&im)?;
        let mut image = image.decode()?.to_rgba8();
        if image.width() * image.height() > 1_000_000 {
            let (w, h) = if image.width() > image.height() {
                (1024, (1024 * image.height()) / image.width())
            } else {
                ((1024 * image.width()) / image.height(), 1024)
            };

            image = resize(&image, w, h, FilterType::Gaussian);
        }

        Ok(Control::Event(ImEvent::AddImage(Cell::new((
            txt_str, txt_color, im, image,
        )))))
    })?;

    Ok(Control::Unchanged)
}

fn flip_scale(state: &mut Scenery, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
    if !state.crt {
        state.scale = !state.scale;

        let terminal = ctx.terminal();
        let mut terminal = terminal.borrow_mut();
        let backend = terminal.backend_mut();

        let pp = backend.post_processor_mut() as &mut dyn Any;
        let pp = pp
            .downcast_mut::<DefaultPostProcessor>()
            .expect("default post processor");
        pp.scale_to_window(state.scale);

        _ = backend.flush();
    }

    Ok(Control::Changed)
}

fn flip_tools(state: &mut Scenery, _ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
    state.hide_tools = !state.hide_tools;
    Ok(Control::Changed)
}

fn flip_fullscreen(state: &mut Scenery, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
    state.full = !state.full;
    if state.full {
        ctx.window()
            .set_fullscreen(Some(window::Fullscreen::Borderless(None)));
    } else {
        ctx.window().set_fullscreen(None);
    }
    Ok(Control::Changed)
}

fn flip_crt(state: &mut Scenery, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
    state.crt = !state.crt;

    let terminal = ctx.terminal();
    let mut terminal = terminal.borrow_mut();
    let backend = terminal.backend_mut();

    if state.crt {
        backend.update_post_processor(&mut CrtPostProcessorBuilder::new(CrtSettings::default()));
    } else {
        backend.update_post_processor(&mut DefaultPostProcessorBuilder::default());
    }
    _ = backend.flush();
    Ok(Control::Changed)
}

fn flip_text(state: &mut Scenery, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
    if !state.text_overlay.is_focused() {
        ctx.focus().focus(&state.text_overlay);
    } else {
        ctx.focus().focus(&state.images);
    }
    Ok(Control::Changed)
}

fn next_font(ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
    let font = ctx.font_family();
    let installed = installed_mono_fonts();

    let idx = installed.iter().position(|v| v == &font);
    let new_idx = if let Some(idx) = idx {
        if idx + 1 >= installed.len() {
            0
        } else {
            idx + 1
        }
    } else {
        0
    };
    _ = ctx.set_font_family(installed[new_idx].as_str());
    Ok(Control::Changed)
}

fn next_theme(ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
    let name = ctx.theme.name();
    let themes = salsa_themes();
    let mut idx = themes.iter().position(|v| *v == name).unwrap_or_default();
    if idx + 1 >= themes.len() {
        idx = 0;
    } else {
        idx += 1;
    }
    if idx >= themes.len() {
        return Err(anyhow!("no themes?"));
    }
    ctx.theme = create_salsa_theme(themes[idx]);
    Ok(Control::Changed)
}

fn prev_theme(ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
    let name = ctx.theme.name();

    let themes = salsa_themes();
    let mut idx = themes.iter().position(|v| *v == name).unwrap_or_default();
    if idx == 0 {
        idx = themes.len().saturating_sub(1);
    } else {
        idx -= 1;
    }
    if idx >= themes.len() {
        return Err(anyhow!("no themes?"));
    }
    ctx.theme = create_salsa_theme(themes[idx]);
    Ok(Control::Changed)
}

mod image {
    use crate::{GlobalState, ImEvent};
    use anyhow::Error;
    use crossterm::event::MediaKeyCode;
    use image::RgbaImage;
    use rat_salsa_wgpu::timer::{TimerDef, TimerHandle};
    use rat_salsa_wgpu::{Control, SalsaContext};
    use rat_theme4::StyleName;
    use rat_wgpu::image::{ImageArg, ImageFit, ImageHandle};
    use rat_widget::event::util::item_at;
    use rat_widget::event::{ct_event, event_flow};
    use rat_widget::focus::{FocusBuilder, FocusFlag, HasFocus};
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;
    use ratatui::style::{Color, Style};
    use std::cmp::min;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    #[derive(Debug, Default)]
    pub struct Images {
        pub area: Rect,

        pub idx: Option<usize>,
        pub images: Vec<ImageHandle>,
        pub image_files: Vec<PathBuf>,
        pub text: Vec<String>,
        pub text_color: Vec<Color>,
        pub fit: Vec<ImageFit>,
        pub timer: Option<TimerHandle>,
        pub timer_duration: Duration,

        pub tile: bool,
        pub tiles_x: usize,
        pub tiles_y: usize,
        pub tiles: Vec<Rect>,

        pub focus: FocusFlag,
    }

    impl Images {
        pub fn named(name: &str) -> Self {
            Self {
                area: Default::default(),
                idx: Default::default(),
                images: Default::default(),
                image_files: Default::default(),
                text: Default::default(),
                text_color: Default::default(),
                fit: Default::default(),
                timer: Default::default(),
                timer_duration: Default::default(),
                tile: Default::default(),
                tiles_x: Default::default(),
                tiles_y: Default::default(),
                tiles: Default::default(),
                focus: FocusFlag::new().with_name(name),
            }
        }
    }

    impl HasFocus for Images {
        fn build(&self, builder: &mut FocusBuilder) {
            builder.leaf_widget(self);
        }

        fn focus(&self) -> FocusFlag {
            self.focus.clone()
        }

        fn area(&self) -> Rect {
            self.area
        }
    }

    pub fn init(state: &mut Images, _ctx: &mut GlobalState) -> Result<(), Error> {
        state.timer_duration = Duration::from_millis(1000);
        Ok(())
    }

    pub fn render(
        area: Rect,
        buf: &mut Buffer,
        state: &mut Images,
        ctx: &mut GlobalState,
    ) -> Result<(), Error> {
        let Some(idx) = state.idx else { return Ok(()) };

        state.area = area;

        let img_buf = ctx.image_buffer();
        let mut img_buf = img_buf.lock().expect("lock");

        if state.tile {
            state.tiles.clear();

            let px_area = img_buf.rect_px(area);

            // find the tiling that produces the
            // largest square.
            let len = state.images.len();
            let mut a = len;
            let mut b = len;
            let mut width = px_area.2 / a as u32;
            let mut height = px_area.3 / b as u32;
            let mut m = min(width, height);
            for bb in 1..=len {
                for aa in 1..=len {
                    if aa * bb >= len {
                        let new_width = px_area.2 / aa as u32;
                        let new_height = px_area.3 / bb as u32;
                        let mm = min(new_width, new_height);
                        if mm > m {
                            a = aa;
                            b = bb;
                            width = new_width;
                            height = new_height;
                            m = mm;
                        }
                    }
                }
            }

            state.tiles_x = a;
            state.tiles_y = b;

            for y in 0..b {
                for x in 0..a {
                    let idx = y * a + x;
                    if idx < state.images.len() {
                        let img_handle = &state.images[idx];

                        let a = (
                            px_area.0 + x as i32 * width as i32 + 2,
                            px_area.1 + y as i32 * height as i32 + 2,
                            width - 4,
                            height - 4,
                        );

                        img_buf.render_px(
                            img_handle,
                            a,
                            ImageArg::new().fit(ImageFit::FitCenter).clip(a),
                        );

                        let aa = img_buf.px_rect(a);
                        state.tiles.push(aa);
                        if Some(idx) == state.idx {
                            buf.set_style(aa, ctx.theme.style_style(Style::FOCUS));
                        }
                    }
                }
            }
        } else {
            state.tiles.clear();

            let img_handle = &state.images[idx];
            let img_fit = state.fit[idx];

            let px_area = img_buf.rect_px(area);
            img_buf.render_px(
                img_handle,
                px_area,
                ImageArg::new().fit(img_fit).clip(px_area),
            );
        }

        Ok(())
    }

    pub fn event(
        event: &ImEvent,
        state: &mut Images,
        ctx: &mut GlobalState,
    ) -> Result<Control<ImEvent>, Error> {
        if let ImEvent::Event(event) = event
            && state.is_focused()
        {
            use ImageFit::*;
            use MediaKeyCode::*;

            match event {
                ct_event!(key press '0') => event_flow!(state.set_image_fit(Fill)?),
                ct_event!(key press '1') => event_flow!(state.set_image_fit(HorizontalStart)?),
                ct_event!(key press '2') => event_flow!(state.set_image_fit(HorizontalCenter)?),
                ct_event!(key press '3') => event_flow!(state.set_image_fit(HorizontalEnd)?),
                ct_event!(key press '4') => event_flow!(state.set_image_fit(FitStart)?),
                ct_event!(key press '5') => event_flow!(state.set_image_fit(FitCenter)?),
                ct_event!(key press '6') => event_flow!(state.set_image_fit(FitEnd)?),
                ct_event!(key press '7') => event_flow!(state.set_image_fit(VerticalStart)?),
                ct_event!(key press '8') => event_flow!(state.set_image_fit(VerticalCenter)?),
                ct_event!(key press '9') => event_flow!(state.set_image_fit(VerticalEnd)?),

                ct_event!(keycode press Delete) => event_flow!(state.del_img()?),
                ct_event!(keycode press CONTROL-Delete) => event_flow!(state.clear_img(ctx)?),

                ct_event!(keycode press Enter) | ct_event!(key press ' ') if !state.tile => {
                    event_flow!(state.next_img()?)
                }
                ct_event!(keycode press Right)
                | ct_event!(key press '+')
                | ct_event!(scroll down) => {
                    event_flow!(state.next_img()?)
                }
                ct_event!(keycode press Backspace) if !state.tile => {
                    event_flow!(state.prev_img()?)
                }
                ct_event!(keycode press Left) | ct_event!(key press '-') | ct_event!(scroll up) => {
                    event_flow!(state.prev_img()?)
                }

                ct_event!(key press '#') => {
                    event_flow!({
                        ctx.queue_event(ImEvent::TextColor);
                        state.rotate_color()?
                    });
                }
                ct_event!(key press ALT-'#') => {
                    event_flow!({
                        ctx.queue_event(ImEvent::TextColor);
                        state.rotate_color_rev()?
                    });
                }

                ct_event!(keycode press F(3)) | ct_event!(key press '/') => {
                    event_flow!({ state.flip_tile()? });
                }
                ct_event!(keycode press Enter) if state.tile => {
                    event_flow!({ state.flip_tile()? });
                }
                ct_event!(keycode press Up) if state.tile => {
                    event_flow!(state.prev_img_row()?)
                }
                ct_event!(keycode press Down) if state.tile => {
                    event_flow!(state.next_img_row()?)
                }

                ct_event!(keycode press Media(Play)) => event_flow!(state.play(ctx)?),
                ct_event!(keycode press Media(Pause)) | ct_event!(keycode press Media(Stop)) => {
                    event_flow!(state.pause(ctx)?)
                }
                ct_event!(keycode press F(2))
                | ct_event!(key press '*')
                | ct_event!(keycode press Media(PlayPause)) => {
                    event_flow!(state.play_pause(ctx)?)
                }
                ct_event!(keycode press Down)
                | ct_event!(key press ALT-'-')
                | ct_event!(keycode press Media(LowerVolume)) => {
                    event_flow!(state.decr_duration(ctx)?)
                }
                ct_event!(keycode press Up)
                | ct_event!(key press ALT-'+')
                | ct_event!(keycode press Media(RaiseVolume)) => {
                    event_flow!(state.incr_duration(ctx)?)
                }

                ct_event!(mouse down Left for x,y) => {
                    event_flow!(if let Some(idx) = item_at(&state.tiles, *x, *y) {
                        state.idx = Some(idx);
                        Control::Changed
                    } else {
                        Control::Continue
                    })
                }

                // todo: free drag
                _ => {}
            }
        }

        if let ImEvent::AddImage(im) = event {
            event_flow!({
                let (txt, txt_color, txt_path, im) = im.take();
                state.add_img(txt, txt_color, txt_path, im, ctx)?
            })
        }

        if let ImEvent::TimeOut(t) = event {
            if state.timer == Some(t.handle) {
                event_flow!(state.next_img()?);
            }
        }

        Ok(Control::Continue)
    }

    impl Images {
        pub fn text(&self) -> &str {
            if let Some(idx) = self.idx {
                &self.text[idx]
            } else {
                ""
            }
        }

        pub fn text_color(&self) -> Color {
            if let Some(idx) = self.idx {
                self.text_color[idx]
            } else {
                Color::Black
            }
        }

        pub fn rotate_color(&mut self) -> Result<Control<ImEvent>, Error> {
            if let Some(idx) = self.idx {
                let color = self.text_color[idx];
                let new_color = match color {
                    Color::Black => Color::Red,
                    Color::Red => Color::Green,
                    Color::Green => Color::Yellow,
                    Color::Yellow => Color::Blue,
                    Color::Blue => Color::Magenta,
                    Color::Magenta => Color::Cyan,
                    Color::Cyan => Color::Gray,
                    Color::Gray => Color::DarkGray,
                    Color::DarkGray => Color::LightRed,
                    Color::LightRed => Color::LightGreen,
                    Color::LightGreen => Color::LightYellow,
                    Color::LightYellow => Color::LightBlue,
                    Color::LightBlue => Color::LightMagenta,
                    Color::LightMagenta => Color::LightCyan,
                    Color::LightCyan => Color::White,
                    Color::White => Color::Black,
                    _ => Color::Black,
                };
                self.text_color[idx] = new_color;
                Ok(Control::Changed)
            } else {
                Ok(Control::Continue)
            }
        }

        pub fn rotate_color_rev(&mut self) -> Result<Control<ImEvent>, Error> {
            if let Some(idx) = self.idx {
                let color = self.text_color[idx];
                let new_color = match color {
                    Color::Black => Color::White,
                    Color::Red => Color::Black,
                    Color::Green => Color::Red,
                    Color::Yellow => Color::Green,
                    Color::Blue => Color::Yellow,
                    Color::Magenta => Color::Blue,
                    Color::Cyan => Color::Magenta,
                    Color::Gray => Color::Cyan,
                    Color::DarkGray => Color::Gray,
                    Color::LightRed => Color::DarkGray,
                    Color::LightGreen => Color::LightRed,
                    Color::LightYellow => Color::LightGreen,
                    Color::LightBlue => Color::LightYellow,
                    Color::LightMagenta => Color::LightBlue,
                    Color::LightCyan => Color::LightMagenta,
                    Color::White => Color::LightCyan,
                    _ => Color::White,
                };
                self.text_color[idx] = new_color;
                Ok(Control::Changed)
            } else {
                Ok(Control::Continue)
            }
        }

        pub fn flip_tile(&mut self) -> Result<Control<ImEvent>, Error> {
            self.tile = !self.tile;
            Ok(Control::Changed)
        }

        pub fn set_text(&mut self, txt: String) {
            if let Some(idx) = self.idx {
                self.text[idx] = txt;
            } else {
                // noop
            }
        }

        pub fn set_text_color(&mut self, color: Color) {
            if let Some(idx) = self.idx {
                self.text_color[idx] = color;
            } else {
                // noop
            }
        }

        pub fn image_file(&self) -> Option<&Path> {
            if let Some(idx) = self.idx {
                Some(&self.image_files[idx])
            } else {
                None
            }
        }

        pub fn add_img(
            &mut self,
            txt: String,
            txt_color: Color,
            txt_path: PathBuf,
            im: RgbaImage,
            ctx: &mut GlobalState,
        ) -> Result<Control<ImEvent>, Error> {
            let rgba = im.into_flat_samples();
            let (_c, w, h) = rgba.extents();
            let h_img = ctx.terminal().borrow_mut().backend_mut().add_image(
                &rgba.samples,
                w as u32,
                h as u32,
            );

            match self.idx {
                None => {
                    self.images.push(h_img);
                    self.text.push(txt.clone());
                    self.text_color.push(txt_color);
                    self.image_files.push(txt_path.clone());
                    self.fit.push(ImageFit::FitCenter);
                    self.idx = Some(0);
                }
                Some(idx) if idx + 1 < self.images.len() => {
                    let txt_color = if txt_color == Color::Reset {
                        self.text_color[idx]
                    } else {
                        txt_color
                    };
                    let fit = self.fit[idx];
                    self.images.insert(idx + 1, h_img);
                    self.text.insert(idx + 1, txt.clone());
                    self.text_color.insert(idx + 1, txt_color);
                    self.image_files.insert(idx + 1, txt_path.clone());
                    self.fit.insert(idx + 1, fit);
                    self.idx = Some(idx + 1);
                }
                Some(idx) => {
                    let txt_color = if txt_color == Color::Reset {
                        self.text_color[idx]
                    } else {
                        txt_color
                    };
                    let fit = self.fit[idx];
                    self.images.push(h_img);
                    self.text.push(txt.clone());
                    self.text_color.push(txt_color);
                    self.image_files.push(txt_path.clone());
                    self.fit.push(fit);
                    self.idx = Some(self.images.len() - 1);
                }
            }

            Ok(Control::Changed)
        }

        pub fn clear_img(&mut self, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
            self.images.clear();
            self.text.clear();
            self.text_color.clear();
            self.image_files.clear();
            self.fit.clear();
            self.idx = None;
            if let Some(timer) = self.timer.take() {
                ctx.remove_timer(timer);
            }
            Ok(Control::Changed)
        }

        pub fn del_img(&mut self) -> Result<Control<ImEvent>, Error> {
            if let Some(idx) = self.idx {
                self.fit.remove(idx);
                self.text.remove(idx);
                self.text_color.remove(idx);
                self.image_files.remove(idx);
                self.images.remove(idx);
                if self.images.is_empty() {
                    self.idx = None;
                } else if idx >= self.images.len() {
                    self.idx = Some(self.images.len() - 1);
                }
                Ok(Control::Changed)
            } else {
                Ok(Control::Continue)
            }
        }

        pub fn image_fit(&mut self) -> Option<ImageFit> {
            if let Some(idx) = self.idx {
                Some(self.fit[idx])
            } else {
                None
            }
        }

        pub fn set_image_fit(&mut self, fit: ImageFit) -> Result<Control<ImEvent>, Error> {
            if let Some(idx) = self.idx {
                self.fit[idx] = fit;
                Ok(Control::Changed)
            } else {
                Ok(Control::Continue)
            }
        }

        pub fn prev_img(&mut self) -> Result<Control<ImEvent>, Error> {
            match &mut self.idx {
                None => Ok(Control::Continue),
                Some(idx) => {
                    if *idx > 0 {
                        *idx -= 1;
                    } else {
                        *idx = self.images.len() - 1;
                    }
                    Ok(Control::Changed)
                }
            }
        }

        pub fn next_img(&mut self) -> Result<Control<ImEvent>, Error> {
            match &mut self.idx {
                None => Ok(Control::Continue),
                Some(idx) => {
                    *idx += 1;
                    if *idx >= self.images.len() {
                        *idx = 0;
                    }
                    Ok(Control::Changed)
                }
            }
        }

        pub fn prev_img_row(&mut self) -> Result<Control<ImEvent>, Error> {
            if !self.tile || self.tiles_y == 0 {
                return Ok(Control::Continue);
            }
            match &mut self.idx {
                None => Ok(Control::Continue),
                Some(idx) => {
                    let mut row = *idx / self.tiles_x;
                    let mut col = *idx % self.tiles_x;

                    if row > 0 {
                        row -= 1;
                    } else if row == 0 {
                        if col > 0 {
                            row = self.tiles_y - 1;
                            col -= 1;
                        } else {
                            row = self.tiles_y - 1;
                            col = self.tiles_x - 1;
                        }
                        if row * self.tiles_x + col >= self.images.len() {
                            row -= 1;
                        }
                    }

                    *idx = row * self.tiles_x + col;

                    Ok(Control::Changed)
                }
            }
        }

        pub fn next_img_row(&mut self) -> Result<Control<ImEvent>, Error> {
            if !self.tile || self.tiles_y == 0 {
                return Ok(Control::Continue);
            }
            match &mut self.idx {
                None => Ok(Control::Continue),
                Some(idx) => {
                    let mut row = *idx / self.tiles_x;
                    let mut col = *idx % self.tiles_x;

                    if row + 2 < self.tiles_y {
                        row += 1;
                    } else if row + 1 < self.tiles_y {
                        if (row + 1) * self.tiles_x + col >= self.images.len() {
                            row = 0;
                            col += 1;
                            if col >= self.tiles_x {
                                col = 0;
                            }
                        } else {
                            row += 1;
                        }
                    } else {
                        row = 0;
                        col += 1;
                        if col >= self.tiles_x {
                            col = 0;
                        }
                    }

                    *idx = row * self.tiles_x + col;

                    Ok(Control::Changed)
                }
            }
        }

        pub fn incr_duration(&mut self, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
            if self.timer_duration.as_millis() > 1000 {
                self.timer_duration += Duration::from_millis(500);
            } else {
                self.timer_duration += Duration::from_millis(100);
            }

            if self.timer.is_some() {
                self.timer = Some(ctx.replace_timer(
                    self.timer,
                    TimerDef::new().timer(self.timer_duration).repeat_forever(),
                ));
            }

            Ok(Control::Continue)
        }

        pub fn decr_duration(&mut self, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
            if self.timer_duration.as_millis() > 1000 {
                self.timer_duration -= Duration::from_millis(500);
            } else if self.timer_duration.as_millis() > 100 {
                self.timer_duration -= Duration::from_millis(100);
            } else {
                // noop
            }

            if self.timer.is_some() {
                self.timer = Some(ctx.replace_timer(
                    self.timer,
                    TimerDef::new().timer(self.timer_duration).repeat_forever(),
                ));
            }

            Ok(Control::Changed)
        }

        pub fn play_pause(&mut self, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
            if self.timer.is_some() {
                self.pause(ctx)
            } else {
                self.play(ctx)
            }
        }

        pub fn play(&mut self, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
            self.timer = Some(ctx.replace_timer(
                self.timer,
                TimerDef::new().timer(self.timer_duration).repeat_forever(),
            ));
            Ok(Control::Changed)
        }

        pub fn pause(&mut self, ctx: &mut GlobalState) -> Result<Control<ImEvent>, Error> {
            if let Some(timer) = self.timer {
                ctx.remove_timer(timer);
                self.timer = None;
            }
            Ok(Control::Changed)
        }
    }
}

pub fn error(
    event: Error,
    state: &mut Scenery,
    _ctx: &mut GlobalState,
) -> Result<Control<ImEvent>, Error> {
    error!("ERROR {:#?}", event);
    state.error_dlg.append(format!("{:?}", &*event).as_str());
    Ok(Control::Changed)
}

fn setup_logging() -> Result<(), Error> {
    if let Some(_cache) = dirs::cache_dir() {
        // let log_path = cache.join("rat-salsa");
        let log_path = PathBuf::from(".");
        if !log_path.exists() {
            fs::create_dir_all(&log_path)?;
        }

        let log_file = log_path.join("im.log");
        _ = fs::remove_file(&log_file);
        fern::Dispatch::new()
            .format(|out, message, _record| {
                out.finish(format_args!("{}", message)) //
            })
            .level(log::LevelFilter::Debug)
            .chain(fern::log_file(&log_file)?)
            .apply()?;
    }
    Ok(())
}
