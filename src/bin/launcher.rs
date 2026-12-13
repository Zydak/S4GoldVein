#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::{
    collections::VecDeque,
    ffi::{CStr, CString, c_void},
    io::BufRead,
    mem::zeroed,
    path::Path,
    sync::mpsc::{self, Receiver, Sender},
};

use bin_utils::process::remote::{ProcessOutput, create_suspended_process_with_output};
use eframe::egui;
use windows::Win32::Foundation::MAX_PATH;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOA, SHBrowseForFolderA, SHGetPathFromIDListA,
};
use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::{PCSTR, PCWSTR, PSTR};

fn pick_folder(title_text: &str) -> Option<String> {
    let title = CString::new(title_text).unwrap();
    let mut display_name = [0u8; MAX_PATH as usize];
    let mut path_buf = [0u8; MAX_PATH as usize];

    unsafe {
        let mut bi = BROWSEINFOA {
            pszDisplayName: PSTR(display_name.as_mut_ptr()),
            lpszTitle: PCSTR(title.as_ptr() as *const u8),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            ..zeroed()
        };
        let pidl = SHBrowseForFolderA(&mut bi);
        if pidl.is_null() {
            return None;
        }
        let ok = SHGetPathFromIDListA(pidl, &mut path_buf).as_bool();
        CoTaskMemFree(Some(pidl as *const c_void));
        if !ok {
            return None;
        }
        let cstr = CStr::from_ptr(path_buf.as_ptr() as *const i8);
        Some(cstr.to_string_lossy().into_owned())
    }
}

fn is_valid_game_folder(path: &str) -> bool {
    !path.trim().is_empty() && Path::new(path).join("Exe").join("S4_Main.exe").is_file()
}

enum LauncherEvent {
    Log(String),
    Exited(u32),
}

fn send_log(sender: &Sender<LauncherEvent>, context: &egui::Context, message: impl Into<String>) {
    let _ = sender.send(LauncherEvent::Log(message.into()));
    context.request_repaint();
}

fn spawn_pipe_reader(output: ProcessOutput, sender: Sender<LauncherEvent>, context: egui::Context) {
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(output);
        let mut line_bytes = Vec::new();
        loop {
            line_bytes.clear();
            match reader.read_until(b'\n', &mut line_bytes) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    while matches!(line_bytes.last(), Some(b'\n' | b'\r')) {
                        line_bytes.pop();
                    }
                    send_log(
                        &sender,
                        &context,
                        String::from_utf8_lossy(&line_bytes).into_owned(),
                    );
                }
            }
        }
    });
}

fn run_launch(
    settings: &LauncherSettings,
    queue_sender: &Sender<LauncherEvent>,
    context: &egui::Context,
) -> Result<u32, String> {
    let mut current_path =
        std::env::current_exe().map_err(|e| format!("current_exe failed: {e}"))?;
    current_path.pop();
    let dll_path_buf = current_path.join("GoldVeinMod.dll");
    let exe_path = Path::new(&settings.directory)
        .join("Exe")
        .join("S4_Main.exe");

    send_log(
        queue_sender,
        context,
        format!("[LAUNCHER] Game dir: {}", settings.directory),
    );
    send_log(
        queue_sender,
        context,
        format!("[LAUNCHER] Target DLL: {}", dll_path_buf.display()),
    );
    send_log(
        queue_sender,
        context,
        format!("[LAUNCHER] Target EXE: {}", exe_path.display()),
    );
    send_log(
        queue_sender,
        context,
        format!(
            "[LAUNCHER] Settings: res={}x{}, window_mode={}, dx11={}, in_game_hd={}, center_zoom={}, skip_trailers={}, shadows={}, ui={}, unlock_campaigns={}",
            settings.resolution_width,
            settings.resolution_height,
            settings.window_mode.as_env_str(),
            settings.dx11_presenter,
            settings.in_game_resolution,
            settings.center_zoom,
            settings.skip_intro_trailers,
            settings.transparent_shadows,
            settings.transparent_ui,
            settings.unlock_campaigns
        ),
    );

    if !dll_path_buf.is_file() {
        return Err(format!(
            "Payload DLL not found on disk: {}",
            dll_path_buf.display()
        ));
    }

    let exe_dir = Path::new(&settings.directory).join("Exe");
    for required in ["S4_Main.exe", "GfxEngine.dll", "GuiEngine2.dll"] {
        let p = exe_dir.join(required);
        if !p.is_file() {
            return Err(format!("Required game file missing: {}", p.display()));
        }
    }

    let counts_csv = settings
        .campaign_unlock_counts
        .iter()
        .map(|c| c.to_string())
        .collect::<Vec<_>>()
        .join(",");
    // Safe: only this worker thread launches the game process and nothing reads these vars concurrently in-process.
    unsafe {
        std::env::set_var("S4_RES_W", settings.resolution_width.to_string());
        std::env::set_var("S4_RES_H", settings.resolution_height.to_string());
        std::env::set_var("S4_WINDOW_MODE", settings.window_mode.as_env_str());
        std::env::set_var("S4_DX11_PRESENTER", settings.dx11_presenter.to_string());
        std::env::set_var(
            "S4_IN_GAME_RESOLUTION",
            settings.in_game_resolution.to_string(),
        );
        std::env::set_var("S4_CENTER_ZOOM", settings.center_zoom.to_string());
        std::env::set_var("S4_SKIP_TRAILERS", settings.skip_intro_trailers.to_string());
        std::env::set_var(
            "S4_TRANSPARENT_SHADOWS",
            settings.transparent_shadows.to_string(),
        );
        std::env::set_var("S4_TRANSPARENT_UI", settings.transparent_ui.to_string());
        std::env::set_var("S4_UNLOCK_CAMPAIGNS", settings.unlock_campaigns.to_string());
        std::env::set_var("S4_CAMPAIGN_COUNTS", counts_csv);
    }

    let exe_str = exe_path
        .to_str()
        .ok_or_else(|| format!("Invalid UTF-8 path for executable: {}", exe_path.display()))?;
    let mut child = create_suspended_process_with_output(exe_str, &settings.directory)
        .map_err(|e| format!("Failed starting {}: {e}", exe_path.display()))?;

    if let Some(output) = child.take_output() {
        spawn_pipe_reader(output, queue_sender.clone(), context.clone());
    }
    send_log(
        queue_sender,
        context,
        "[LAUNCHER] Started suspended; trapping OEP and injecting GoldVeinMod.dll...",
    );

    let init_mod_status = child
        .inject_at_oep(&dll_path_buf.to_string_lossy(), "init_mod", None)
        .map_err(|e| format!("{e}"))?;

    if init_mod_status != 0 {
        send_log(
            queue_sender,
            context,
            format!("[LAUNCHER] init_mod failed with {init_mod_status}"),
        );
        child
            .terminate()
            .map_err(|error| format!("terminate failed with error: {error}"))?;
        return Err("init_mod failed".to_owned());
    }

    send_log(
        queue_sender,
        context,
        "[LAUNCHER] init_mod completed; S4_Main.exe running...",
    );

    let exit_code = child
        .wait()
        .map_err(|e| format!("Waiting for S4_Main.exe failed: {e}"))?;
    Ok(exit_code)
}

fn launch_game(
    launcher_settings: LauncherSettings,
    queue_sender: Sender<LauncherEvent>,
    context: egui::Context,
) {
    let exit_code = match run_launch(&launcher_settings, &queue_sender, &context) {
        Ok(code) => code,
        Err(err) => {
            send_log(&queue_sender, &context, format!("[ERROR] {err}"));
            1
        }
    };
    let _ = queue_sender.send(LauncherEvent::Exited(exit_code));
    context.request_repaint();
}

#[derive(PartialEq)]
enum Tab {
    Patches,
    Campaigns,
    Console,
}

#[derive(Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
enum WindowMode {
    #[default]
    Auto,
    Windowed,
    Borderless,
}

impl WindowMode {
    fn as_env_str(self) -> &'static str {
        match self {
            WindowMode::Auto => "auto",
            WindowMode::Windowed => "windowed",
            WindowMode::Borderless => "borderless",
        }
    }
}

const CAMPAIGN_COUNT: usize = 15;
const CAMPAIGN_MAX_MISSIONS: [u8; CAMPAIGN_COUNT] = [3, 3, 3, 12, 5, 5, 5, 3, 3, 1, 4, 4, 4, 4, 12];

#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct LauncherSettings {
    resolution_index: usize,
    resolution_width: u32,
    resolution_height: u32,
    window_mode: WindowMode,
    dx11_presenter: bool,
    in_game_resolution: bool,
    center_zoom: bool,
    skip_intro_trailers: bool,
    transparent_shadows: bool,
    transparent_ui: bool,
    unlock_campaigns: bool,
    campaign_unlock_counts: [u8; CAMPAIGN_COUNT],
    directory: String,
}

impl Default for LauncherSettings {
    fn default() -> Self {
        Self {
            resolution_index: 1,
            resolution_width: 1920,
            resolution_height: 1080,
            window_mode: WindowMode::Auto,
            dx11_presenter: true,
            in_game_resolution: true,
            center_zoom: true,
            skip_intro_trailers: true,
            transparent_shadows: true,
            transparent_ui: true,
            unlock_campaigns: true,
            campaign_unlock_counts: CAMPAIGN_MAX_MISSIONS,
            directory: String::new(),
        }
    }
}

const MAX_LOG_LINES: usize = 2000;

struct LauncherGui {
    game_running: bool,
    tab: Tab,
    launcher_settings: LauncherSettings,
    patch_filter: String,
    logs: VecDeque<String>,
    log_receiver: Option<Receiver<LauncherEvent>>,
}

impl LauncherGui {
    fn new(creation_context: &eframe::CreationContext<'_>) -> Self {
        let mut visuals = egui::Visuals::dark();

        visuals.selection.bg_fill = egui::Color32::from_rgb(75, 75, 75);
        visuals.selection.stroke = egui::Stroke::new(1.0, egui::Color32::from_rgb(230, 230, 230));
        visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_rgb(65, 65, 65);
        visuals.widgets.hovered.bg_fill = egui::Color32::from_rgb(65, 65, 65);
        visuals.widgets.hovered.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(140, 140, 140));
        visuals.widgets.active.weak_bg_fill = egui::Color32::from_rgb(85, 85, 85);
        visuals.widgets.active.bg_fill = egui::Color32::from_rgb(85, 85, 85);
        visuals.widgets.active.bg_stroke =
            egui::Stroke::new(1.0, egui::Color32::from_rgb(180, 180, 180));

        creation_context.egui_ctx.set_theme(egui::Theme::Dark);
        creation_context
            .egui_ctx
            .set_visuals_of(egui::Theme::Dark, visuals.clone());
        creation_context
            .egui_ctx
            .set_visuals_of(egui::Theme::Light, visuals);

        let mut current_path = std::env::current_exe().unwrap();
        current_path.pop();
        let config_path = current_path.join("GoldVein.conf");
        let launcher_settings = match std::fs::read_to_string(config_path) {
            Ok(contents) => serde_json::from_str(&contents).unwrap_or_default(),
            Err(_) => LauncherSettings::default(),
        };

        Self {
            game_running: false,
            tab: Tab::Patches,
            launcher_settings,
            patch_filter: String::new(),
            logs: VecDeque::from([String::from("Console Started")]),
            log_receiver: None,
        }
    }

    fn push_log(logs: &mut VecDeque<String>, line: impl Into<String>) {
        while logs.len() >= MAX_LOG_LINES {
            logs.pop_front();
        }
        logs.push_back(line.into());
    }

    fn save_config(&self) {
        let json = serde_json::to_string_pretty(&self.launcher_settings)
            .expect("Failed to serialize launcher settings");
        let mut current_path = std::env::current_exe().unwrap();
        current_path.pop();
        let config_path = current_path.join("GoldVein.conf");
        std::fs::write(config_path, json).expect("Failed to write launcher settings file");
    }

    fn draw_top_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::top("header").show(ui, |ui| {
            ui.add_space(4.0);
            ui.add_space(6.0);
            ui.add_enabled_ui(!self.game_running, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::Patches, "Patches");
                    ui.selectable_value(&mut self.tab, Tab::Campaigns, "Campaigns");
                    ui.selectable_value(&mut self.tab, Tab::Console, "Console");
                });
            });
            ui.add_space(2.0);
        });
    }

    fn draw_main_panel(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            if self.game_running {
                self.tab = Tab::Console
            }
            match self.tab {
                Tab::Patches => {
                    self.draw_patches_tab(ui);
                }
                Tab::Campaigns => {
                    self.draw_campaigns_tab(ui);
                }
                Tab::Console => {
                    self.draw_console_tab(ui);
                }
            }
        });
    }

    fn draw_bottom_panel(&mut self, ui: &mut egui::Ui) {
        egui::Panel::bottom("footer").show(ui, |ui| {
            ui.add_space(4.0);
            let valid_path = is_valid_game_folder(&self.launcher_settings.directory);

            ui.horizontal(|ui| {
                ui.label("Game Folder:");
                let browse_w = 76.0;
                let text_w =
                    (ui.available_width() - browse_w - ui.spacing().item_spacing.x).max(80.0);
                ui.add_enabled(
                    !self.game_running,
                    egui::TextEdit::singleline(&mut self.launcher_settings.directory)
                        .desired_width(text_w)
                        .hint_text("Select Settlers 4 Gold folder..."),
                );
                if ui
                    .add_enabled(!self.game_running, egui::Button::new("Browse..."))
                    .clicked()
                {
                    if let Some(picked) = pick_folder("Select Settlers 4 Gold folder") {
                        self.launcher_settings.directory = picked;
                    }
                }
            });

            ui.vertical_centered(|ui| {
                if self.launcher_settings.directory.trim().is_empty() {
                    ui.label(
                        egui::RichText::new(
                            "Select the Settlers 4 Gold root folder (contains Exe\\S4_Main.exe)",
                        )
                        .small()
                        .weak(),
                    );
                } else if valid_path {
                    ui.label(
                        egui::RichText::new("Valid Settlers 4 folder (Exe\\S4_Main.exe found)")
                            .color(egui::Color32::from_rgb(120, 210, 140)),
                    );
                } else {
                    ui.label(
                        egui::RichText::new("Invalid folder: Exe\\S4_Main.exe not found")
                            .color(egui::Color32::from_rgb(235, 100, 100)),
                    );
                }
            });

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let reset_width = 72.0;
                let launch_width = 176.0;
                let spacing = ui.spacing().item_spacing.x;
                let total_width = reset_width + spacing + launch_width;
                ui.add_space(((ui.available_width() - total_width) * 0.5).max(0.0));

                let label = if self.game_running {
                    "GAME RUNNING..."
                } else {
                    "LAUNCH SETTLERS 4"
                };

                let reset_btn = egui::Button::new(egui::RichText::new("Reset"))
                    .min_size(egui::vec2(reset_width, 28.0))
                    .corner_radius(6.0);

                let launch_btn = egui::Button::new(egui::RichText::new(label))
                    .min_size(egui::vec2(launch_width, 28.0))
                    .corner_radius(6.0);

                if ui.add_enabled(!self.game_running, reset_btn).clicked() {
                    self.launcher_settings = LauncherSettings::default();
                }

                if ui
                    .add_enabled(!self.game_running && valid_path, launch_btn)
                    .clicked()
                {
                    let (sender, receiver) = mpsc::channel();
                    self.log_receiver = Some(receiver);
                    self.game_running = true;
                    self.tab = Tab::Console;
                    let ctx = ui.ctx().clone();
                    let settings = self.launcher_settings.clone();
                    std::thread::spawn(move || launch_game(settings, sender, ctx));
                }
            });
            ui.add_space(4.0);
        });
    }

    fn draw_patches_tab(&mut self, ui: &mut egui::Ui) {
        ui.columns(2, |columns|
        {
            columns[0].group(|ui|
            {
                ui.heading("Display");
                ui.add_space(6.0);

                egui::ScrollArea::vertical().id_salt("Left").auto_shrink([false, false]).show(ui, |ui|
                {
                    let resolutions = [
                        ("1280 x 720", 1280, 720),
                        ("1920 x 1080", 1920, 1080),
                        ("2560 x 1440", 2560, 1440),
                        ("3840 x 2160", 3840, 2160),
                        ("Custom", 0, 0),
                    ];

                    egui::ComboBox::from_label("Resolution")
                        .selected_text(resolutions[self.launcher_settings.resolution_index].0)
                        .show_ui(ui, |ui|
                        {
                            for (i, (label, _, _)) in resolutions.iter().enumerate()
                            {
                                ui.selectable_value(&mut self.launcher_settings.resolution_index, i, *label);
                            }
                        });

                    if self.launcher_settings.resolution_index == resolutions.len() - 1
                    {
                        ui.horizontal(|ui|
                        {
                            ui.label("Custom:");
                            ui.add(egui::DragValue::new(&mut self.launcher_settings.resolution_width).range(800..=3840).suffix(" px"));
                            ui.label("×");
                            ui.add(egui::DragValue::new(&mut self.launcher_settings.resolution_height).range(600..=2160).suffix(" px"));
                        });
                    }
                    else
                    {
                        self.launcher_settings.resolution_width = resolutions[self.launcher_settings.resolution_index].1;
                        self.launcher_settings.resolution_height = resolutions[self.launcher_settings.resolution_index].2;
                    }

                    ui.add_space(6.0);
                    ui.label("Window Mode");
                    ui.horizontal(|ui|
                    {
                        ui.radio_value(&mut self.launcher_settings.window_mode, WindowMode::Borderless, "Borderless");
                        ui.radio_value(&mut self.launcher_settings.window_mode, WindowMode::Windowed, "Windowed");
                        ui.radio_value(&mut self.launcher_settings.window_mode, WindowMode::Auto, "Auto");
                    });
                    ui.label(egui::RichText::new("In Auto mode, toggle Windowed / Borderless in-game with F11 or Alt+Enter.").weak());
                    ui.label(egui::RichText::new("If you're running a tiling manager like i3 or dwm, please launch in Borderless mode.").weak());
                });
            });

            columns[1].group(|ui|
            {
                ui.horizontal(|ui|
                {
                    ui.label("Filter patches:");
                    ui.add(egui::TextEdit::singleline(&mut self.patch_filter).hint_text("type e.g. zoom, dx11..."));
                });
                ui.add_space(8.0);

                let filter = self.patch_filter.to_lowercase();
                let matches = |name: &str| filter.is_empty() || name.to_lowercase().contains(&filter);

                egui::ScrollArea::vertical().id_salt("Right").auto_shrink([false, false]).show(ui, |ui|
                {
                    if matches("In Game Resolution")
                    {
                        Self::toggle_row(
                            ui,
                            "In Game Resolution",
                            "Modifies resolution in game",
                            &mut self.launcher_settings.in_game_resolution
                        );
                    }
                    if matches("Center Zoom Fix")
                    {
                        Self::toggle_row(
                            ui,
                            "Center Zoom Fix",
                            "Makes zoom centered on screen",
                            &mut self.launcher_settings.center_zoom
                        );
                    }
                    if matches("Skip Intro Trailers")
                    {
                        Self::toggle_row(
                            ui,
                            "Skip Intro Trailers",
                            "Disables into trailers",
                            &mut self.launcher_settings.skip_intro_trailers
                        );
                    }
                    if matches("Transparent shadows")
                    {
                        Self::toggle_row(
                            ui,
                            "Transparent shadows",
                            "Enables shadow transparency instead of dithering",
                            &mut self.launcher_settings.transparent_shadows
                        );
                    }
                    if matches("Transparent UI")
                    {
                        Self::toggle_row(
                            ui,
                            "Transparent UI",
                            "Enables UI transparency instead of dithering",
                            &mut self.launcher_settings.transparent_ui
                        );
                    }
                    if matches("Unlock Campaign Missions")
                    {
                        Self::toggle_row(
                            ui,
                            "Unlock Campaign Missions",
                            "Overrides unlocked mission counts (configure in Campaigns tab)",
                            &mut self.launcher_settings.unlock_campaigns
                        );
                    }
                });
            });
        });
    }

    fn draw_campaigns_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.checkbox(
                &mut self.launcher_settings.unlock_campaigns,
                "Enable campaign unlock override",
            );
            if ui.button("Unlock All").clicked() {
                self.launcher_settings.unlock_campaigns = true;
                self.launcher_settings.campaign_unlock_counts = CAMPAIGN_MAX_MISSIONS;
            }
            if ui.button("Mission 1 Only").clicked() {
                for (i, slot) in self
                    .launcher_settings
                    .campaign_unlock_counts
                    .iter_mut()
                    .enumerate()
                {
                    *slot = if i + 1 == 10 { 0 } else { 1 };
                }
            }
        });
        ui.label(
            egui::RichText::new("Mission wins still save normally to Config\\MiscData2.cfg.")
                .weak(),
        );
        ui.add_space(6.0);

        let groups: [(&str, &[(usize, &str)]); 3] = [
            (
                "Base Game",
                &[(0, "Roman"), (1, "Viking"), (2, "Maya"), (3, "Dark Tribe")],
            ),
            (
                "Mission CD: The New World",
                &[
                    (4, "Roman"),
                    (5, "Viking"),
                    (6, "Maya"),
                    (7, "Settlement"),
                    (8, "Conflict"),
                    (9, "Bonus Mission"),
                ],
            ),
            (
                "Add-On: The Trojans",
                &[
                    (10, "Roman"),
                    (11, "Viking"),
                    (12, "Maya"),
                    (13, "Settle"),
                    (14, "Trojans"),
                ],
            ),
        ];

        egui::ScrollArea::vertical()
            .id_salt("Campaigns")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_enabled_ui(self.launcher_settings.unlock_campaigns, |ui| {
                    for (group_title, items) in groups {
                        ui.group(|ui| {
                            ui.strong(group_title);
                            ui.add_space(4.0);
                            egui::Grid::new(group_title)
                                .num_columns(2)
                                .spacing([16.0, 6.0])
                                .show(ui, |ui| {
                                    for &(idx, name) in items {
                                        let max_val = CAMPAIGN_MAX_MISSIONS[idx];
                                        ui.label(name);
                                        if idx == 9 {
                                            let mut unlocked =
                                                self.launcher_settings.campaign_unlock_counts[idx]
                                                    != 0;
                                            if ui.checkbox(&mut unlocked, "Unlocked").changed() {
                                                self.launcher_settings.campaign_unlock_counts
                                                    [idx] = u8::from(unlocked);
                                            }
                                        } else {
                                            let val = &mut self
                                                .launcher_settings
                                                .campaign_unlock_counts[idx];
                                            *val = (*val).clamp(1, max_val);
                                            ui.add(
                                                egui::Slider::new(val, 1..=max_val)
                                                    .suffix(format!(" / {max_val}")),
                                            );
                                        }
                                        ui.end_row();
                                    }
                                });
                        });
                        ui.add_space(6.0);
                    }
                });
            });
    }

    fn draw_console_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading("Launcher Log");
            if ui.button("Export Log").clicked() {
                let path = std::env::current_exe()
                    .ok()
                    .and_then(|mut p| {
                        p.pop();
                        Some(p.join("s4_launcher_log.txt"))
                    })
                    .unwrap_or_else(|| std::path::PathBuf::from("s4_launcher_log.txt"));
                let content = self.logs.make_contiguous().join("\n");
                match std::fs::write(&path, content) {
                    Ok(()) => Self::push_log(
                        &mut self.logs,
                        format!("[LAUNCHER] Exported log to {}", path.display()),
                    ),
                    Err(e) => {
                        Self::push_log(&mut self.logs, format!("[ERROR] Failed to export log: {e}"))
                    }
                }
            }
        });
        ui.add_space(4.0);
        egui::Frame::dark_canvas(ui.style()).show(ui, |ui| {
            egui::ScrollArea::vertical()
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in &self.logs {
                        ui.label(egui::RichText::new(line).monospace().size(12.0));
                    }
                });
        });
    }

    fn toggle_row(ui: &mut egui::Ui, title: &str, desc: &str, value: &mut bool) {
        ui.horizontal(|ui| {
            let desired = egui::vec2(38.0, 20.0);
            let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
            if resp.clicked() {
                *value = !*value;
            }

            let how_on = ui.ctx().animate_bool_responsive(resp.id, *value);
            let bg = egui::Color32::from_rgb(50, 50, 50)
                .lerp_to_gamma(egui::Color32::from_rgb(100, 100, 100), how_on);
            ui.painter().rect_filled(rect, 10.0, bg);
            let knob_x = egui::lerp((rect.left() + 10.0)..=(rect.right() - 10.0), how_on);
            ui.painter().circle_filled(
                egui::pos2(knob_x, rect.center().y),
                7.5,
                egui::Color32::WHITE,
            );

            ui.vertical(|ui| {
                ui.strong(title);
                ui.label(egui::RichText::new(desc));
            });
        });
        ui.add_space(4.0);
    }
}

impl eframe::App for LauncherGui {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let mut exited_code = None;
        if let Some(receiver) = &self.log_receiver {
            while let Ok(ev) = receiver.try_recv() {
                match ev {
                    LauncherEvent::Log(line) => Self::push_log(&mut self.logs, line),
                    LauncherEvent::Exited(code) => exited_code = Some(code),
                }
            }
        }
        if let Some(code) = exited_code {
            self.game_running = false;
            self.log_receiver = None;
            Self::push_log(
                &mut self.logs,
                format!("[LAUNCHER] S4_Main.exe exited with code {code}"),
            );
        }

        let prev_settings = self.launcher_settings.clone();
        self.draw_top_panel(ui);
        self.draw_bottom_panel(ui);
        self.draw_main_panel(ui);
        if self.launcher_settings != prev_settings {
            self.save_config();
        }
    }
}

fn main() {
    std::panic::set_hook(Box::new(|info| unsafe {
        let message = match info.payload_as_str() {
            Some(payload) => payload,
            None => "Failed to even retrieve the error message? Something is really fucked up :(",
        };

        let caption = "Error has occured in the launcher";
        let message_wide: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
        let caption_wide: Vec<u16> = caption.encode_utf16().chain(std::iter::once(0)).collect();
        MessageBoxW(
            None,
            PCWSTR(message_wide.as_ptr()),
            PCWSTR(caption_wide.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }));

    let app_icon = std::sync::Arc::new(egui::IconData {
        rgba: include_bytes!("../../images/goldvein_icon_32x32.rgba").to_vec(),
        width: 32,
        height: 32,
    });

    let mut native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([700.0, 500.0])
            .with_min_inner_size([700.0, 500.0])
            .with_icon(app_icon),
        centered: true,
        ..Default::default()
    };
    native_options.glow_options.vsync = false;

    eframe::run_native(
        "GoldVein Launcher",
        native_options,
        Box::new(|cc| Ok(Box::new(LauncherGui::new(cc)))),
    )
    .unwrap();
}
