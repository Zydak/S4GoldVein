use std::{
    ffi::{CString, c_void},
    mem::zeroed,
    ptr::null_mut,
    sync::mpsc::{self, Receiver, Sender},
};

use eframe::egui;

type BOOL = i32;
type DWORD = u32;
type HANDLE = *mut c_void;
type LPVOID = *mut c_void;
type LPCSTR = *const i8;

const CREATE_SUSPENDED: DWORD = 0x00000004;
const MEM_COMMIT: DWORD = 0x1000;
const MEM_RESERVE: DWORD = 0x2000;
const PAGE_READWRITE: DWORD = 0x04;
const INFINITE: DWORD = 0xFFFFFFFF;
const STARTF_USESTDHANDLES: DWORD = 0x00000100;
const HANDLE_FLAG_INHERIT: DWORD = 0x00000001;

#[allow(non_snake_case)]
#[repr(C)]
struct SECURITY_ATTRIBUTES {
    nLength: DWORD,
    lpSecurityDescriptor: LPVOID,
    bInheritHandle: BOOL,
}

#[allow(non_snake_case)]
#[repr(C)]
struct STARTUPINFOA {
    cb: DWORD,
    lpReserved: *mut u8,
    lpDesktop: *mut u8,
    lpTitle: *mut u8,
    dwX: DWORD,
    dwY: DWORD,
    dwXSize: DWORD,
    dwYSize: DWORD,
    dwXCountChars: DWORD,
    dwYCountChars: DWORD,
    dwFillAttribute: DWORD,
    dwFlags: DWORD,
    wShowWindow: u16,
    cbReserved2: u16,
    lpReserved2: *mut u8,
    hStdInput: HANDLE,
    hStdOutput: HANDLE,
    hStdError: HANDLE,
}

#[allow(non_snake_case)]
#[repr(C)]
struct PROCESS_INFORMATION {
    hProcess: HANDLE,
    hThread: HANDLE,
    dwProcessId: DWORD,
    dwThreadId: DWORD,
}

#[link(name = "kernel32")]
unsafe extern "system"
{
    fn CreateProcessA(
        lpApplicationName: LPCSTR,
        lpCommandLine: *mut i8,
        lpProcessAttributes: *mut LPVOID,
        lpThreadAttributes: *mut LPVOID,
        bInheritHandles: BOOL,
        dwCreationFlags: DWORD,
        lpEnvironment: *mut LPVOID,
        lpCurrentDirectory: LPCSTR,
        lpStartupInfo: *mut STARTUPINFOA,
        lpProcessInformation: *mut PROCESS_INFORMATION,
    ) -> BOOL;

    fn VirtualAllocEx(hProcess: HANDLE, lpAddress: LPVOID, dwSize: usize, flAllocationType: DWORD, flProtect: DWORD) -> LPVOID;
    fn WriteProcessMemory(hProcess: HANDLE, lpBaseAddress: LPVOID, lpBuffer: *const c_void, nSize: usize, lpNumberOfBytesWritten: *mut usize) -> BOOL;
    fn GetModuleHandleA(lpModuleName: LPCSTR) -> HANDLE;
    fn GetProcAddress(hModule: HANDLE, lpProcName: LPCSTR) -> *mut c_void;

    fn CreateRemoteThread(
        hProcess: HANDLE,
        lpThreadAttributes: *mut c_void,
        dwStackSize: usize,
        lpStartAddress: *mut c_void,
        lpParameter: LPVOID,
        dwCreationFlags: DWORD,
        lpThreadId: *mut DWORD,
    ) -> HANDLE;

    fn WaitForSingleObject(hHandle: HANDLE, dwMilliseconds: DWORD) -> DWORD;
    fn GetExitCodeThread(hThread: HANDLE, lpExitCode: *mut DWORD) -> BOOL;
    fn ResumeThread(hThread: HANDLE) -> DWORD;
    fn CloseHandle(hObject: HANDLE) -> BOOL;

    fn TerminateProcess(hProcess: HANDLE, uExitCode: DWORD) -> BOOL;
    fn GetExitCodeProcess(hProcess: HANDLE, lpExitCode: *mut DWORD) -> BOOL;
    fn CreatePipe(
        hReadPipe: *mut HANDLE,
        hWritePipe: *mut HANDLE,
        lpPipeAttributes: *mut SECURITY_ATTRIBUTES,
        nSize: DWORD,
    ) -> BOOL;
    fn SetHandleInformation(hObject: HANDLE, dwMask: DWORD, dwFlags: DWORD) -> BOOL;
    fn ReadFile(
        hFile: HANDLE,
        lpBuffer: LPVOID,
        nNumberOfBytesToRead: DWORD,
        lpNumberOfBytesRead: *mut DWORD,
        lpOverlapped: LPVOID,
    ) -> BOOL;
}

const BIF_RETURNONLYFSDIRS: u32 = 0x0001;
const BIF_NEWDIALOGSTYLE: u32 = 0x0040;
const MAX_PATH: usize = 260;

#[allow(non_snake_case)]
#[repr(C)]
struct BROWSEINFOA {
    hwndOwner: HANDLE,
    pidlRoot: *const c_void,
    pszDisplayName: *mut i8,
    lpszTitle: LPCSTR,
    ulFlags: u32,
    lpfn: *const c_void,
    lParam: isize,
    iImage: i32,
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn SHBrowseForFolderA(lpbi: *mut BROWSEINFOA) -> *mut c_void;
    fn SHGetPathFromIDListA(pidl: *const c_void, pszPath: *mut i8) -> BOOL;
}

#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(pv: *mut c_void);
}

fn pick_game_folder() -> Option<String>
{
    let title = CString::new("Select Settlers 4 Gold folder").unwrap();
    let mut display_name = [0i8; MAX_PATH];
    let mut path_buf = [0i8; MAX_PATH];

    unsafe
    {
        let mut bi = BROWSEINFOA
        {
            hwndOwner: null_mut(),
            pidlRoot: null_mut(),
            pszDisplayName: display_name.as_mut_ptr(),
            lpszTitle: title.as_ptr(),
            ulFlags: BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE,
            lpfn: null_mut(),
            lParam: 0,
            iImage: 0,
        };
        let pidl = SHBrowseForFolderA(&mut bi);
        if pidl.is_null()
        {
            return None;
        }
        let ok = SHGetPathFromIDListA(pidl, path_buf.as_mut_ptr());
        CoTaskMemFree(pidl);
        if ok == 0
        {
            return None;
        }
        let cstr = std::ffi::CStr::from_ptr(path_buf.as_ptr());
        Some(cstr.to_string_lossy().into_owned())
    }
}

fn is_valid_game_folder(path: &str) -> bool
{
    if path.trim().is_empty()
    {
        return false;
    }
    std::path::Path::new(path).join("Exe").join("S4_Main.exe").is_file()
}

enum LauncherEvent
{
    Log(String),
    Exited(DWORD),
}

fn send_log(sender: &Sender<LauncherEvent>, context: &egui::Context, message: impl Into<String>)
{
    let _ = sender.send(LauncherEvent::Log(message.into()));
    context.request_repaint();
}

fn spawn_pipe_reader(read_pipe: HANDLE, sender: Sender<LauncherEvent>, context: egui::Context)
{
    let pipe_raw = read_pipe as usize;
    std::thread::spawn(move ||
    {
        let pipe = pipe_raw as HANDLE;
        let mut buf = [0u8; 4096];
        let mut pending = Vec::<u8>::new();

        loop
        {
            let mut bytes_read: DWORD = 0;
            let ok = unsafe
            {
                ReadFile(
                    pipe,
                    buf.as_mut_ptr() as LPVOID,
                    buf.len() as DWORD,
                    &mut bytes_read,
                    null_mut(),
                )
            };
            if ok == 0 || bytes_read == 0
            {
                break;
            }

            pending.extend_from_slice(&buf[..bytes_read as usize]);
            while let Some(pos) = pending.iter().position(|&b| b == b'\n')
            {
                let mut line_bytes: Vec<u8> = pending.drain(..=pos).collect();
                if line_bytes.last() == Some(&b'\n')
                {
                    line_bytes.pop();
                }
                if line_bytes.last() == Some(&b'\r')
                {
                    line_bytes.pop();
                }
                let line = String::from_utf8_lossy(&line_bytes).into_owned();
                let _ = sender.send(LauncherEvent::Log(line));
                context.request_repaint();
            }
        }

        if !pending.is_empty()
        {
            if pending.last() == Some(&b'\r')
            {
                pending.pop();
            }
            let line = String::from_utf8_lossy(&pending).into_owned();
            let _ = sender.send(LauncherEvent::Log(line));
            context.request_repaint();
        }

        unsafe { CloseHandle(pipe); }
    });
}

struct LauncherSettings
{
    resolution_width: u32,
    resolution_height: u32,
    dx11_presenter: bool,
    in_game_resolution: bool,
    center_zoom: bool,
    skip_intro_trailers: bool,
    transparent_shadows: bool,
    transparent_ui: bool
}

fn launch_game(launcher_settings: LauncherSettings, queue_sender: Sender<LauncherEvent>, context: egui::Context)
{
    let mut current_path = std::env::current_exe().unwrap();
    current_path.pop();

    let dll_path_buf = current_path.join("s4_mod.dll");
    let dll_str = dll_path_buf.to_str().unwrap();
    let dll_cstr = CString::new(dll_str).unwrap();

    let exe_path_buf = current_path.join("Exe\\S4_Main.exe");
    let exe_str = exe_path_buf.to_str().unwrap();
    let exe_cstr = CString::new(exe_str).unwrap();

    send_log(&queue_sender, &context, format!("[LAUNCHER] Target DLL: {dll_str}"));
    send_log(&queue_sender, &context, format!("[LAUNCHER] Target EXE: {exe_str}"));

    unsafe
    {
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as DWORD,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let mut read_pipe: HANDLE = null_mut();
        let mut write_pipe: HANDLE = null_mut();
        if CreatePipe(&mut read_pipe, &mut write_pipe, &mut sa, 0) == 0
        {
            send_log(&queue_sender, &context, "[ERROR] CreatePipe failed!");
            let _ = queue_sender.send(LauncherEvent::Exited(1));
            context.request_repaint();
            return;
        }
        // Only the child should inherit write_pipe, so keep read_pipe non inheritable.
        SetHandleInformation(read_pipe, HANDLE_FLAG_INHERIT, 0);

        // Set all the data
        std::env::set_var("S4_RES_W", launcher_settings.resolution_width.to_string());
        std::env::set_var("S4_RES_H", launcher_settings.resolution_height.to_string());
        std::env::set_var("S4_DX11_PRESENTER", launcher_settings.dx11_presenter.to_string());
        std::env::set_var("S4_IN_GAME_RESOLUTION", launcher_settings.in_game_resolution.to_string());
        std::env::set_var("S4_CENTER_ZOOM", launcher_settings.center_zoom.to_string());
        std::env::set_var("S4_SKIP_TRAILERS", launcher_settings.skip_intro_trailers.to_string());
        std::env::set_var("S4_TRANSPARENT_SHADOWS", launcher_settings.transparent_shadows.to_string());
        std::env::set_var("S4_TRANSPARENT_UI", launcher_settings.transparent_ui.to_string());

        let mut startup_info: STARTUPINFOA = zeroed();
        startup_info.cb = std::mem::size_of::<STARTUPINFOA>() as DWORD;
        startup_info.dwFlags = STARTF_USESTDHANDLES;
        startup_info.hStdOutput = write_pipe;
        startup_info.hStdError = write_pipe;
        let mut process_info: PROCESS_INFORMATION = zeroed();

        // start in suspended state with inherited stdout/stderr pipe
        let mut success = CreateProcessA(
            exe_cstr.as_ptr(),
            null_mut(),
            null_mut(),
            null_mut(),
            1,
            CREATE_SUSPENDED,
            null_mut(),
            null_mut(),
            &mut startup_info,
            &mut process_info
        );

        // Close our copy of write_pipe immediately so read_pipe sees EOF when the game exits.
        CloseHandle(write_pipe);

        if success == 0
        {
            CloseHandle(read_pipe);
            send_log(&queue_sender, &context, format!("[ERROR] Failed to start EXE: {exe_str}"));
            let _ = queue_sender.send(LauncherEvent::Exited(1));
            context.request_repaint();
            return;
        }

        spawn_pipe_reader(read_pipe, queue_sender.clone(), context.clone());
        send_log(&queue_sender, &context, format!("[LAUNCHER] Started suspended, pid: {}", process_info.dwProcessId));

        let dll_path_bytes = dll_cstr.as_bytes_with_nul();
        let remote_dll_path_buffer = VirtualAllocEx(
            process_info.hProcess,
            null_mut(),
            dll_path_bytes.len(),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );

        if remote_dll_path_buffer.is_null()
        {
            println!("Virtual alloc failed!");
            TerminateProcess(process_info.hProcess, 1);
            return;
        }

        let mut bytes_written = 0;
        success = WriteProcessMemory(
            process_info.hProcess,
            remote_dll_path_buffer,
            dll_path_bytes.as_ptr() as *const c_void,
            dll_path_bytes.len(),
            &mut bytes_written
        );

        if success == 0
        {
            println!("WriteProcessMemory failed!");
            TerminateProcess(process_info.hProcess, 1);
            return;
        }

        // Locate LoadLibraryA in kernel32.dll
        // NOTE: this looks for LoadLibraryA inside the LAUNCHER executable, but windows uses the same
        // system dll address mappings for all executables(I think?) so this will work anyway, settlers have no ASLR
        // so this should be safe. LoadLibraryA should have the same address in both target and launcher
        // but it's still a todo to find the address of LoadLibraryA inside the S4_Main.exe instead
        // TODO: DEFINITELY fix this before the release because I have no fucking clue how stable this is
        let k32_name = CString::new("kernel32.dll").unwrap();
        let k32 = GetModuleHandleA(k32_name.as_ptr());
        let load_lib_name = CString::new("LoadLibraryA").unwrap();
        let load_lib_addr = GetProcAddress(k32, load_lib_name.as_ptr());

        let remote_thread = CreateRemoteThread(
            process_info.hProcess,
            std::ptr::null_mut(),
            0,
            load_lib_addr,
            remote_dll_path_buffer,
            0,
            std::ptr::null_mut(),
        );

        if !remote_thread.is_null()
        {
            // This can technically deadlock... I think. DllMain shouldn't call any windows api functions
            // listed here: https://learn.microsoft.com/en-us/windows/win32/Dlls/dynamic-link-library-best-practices
            // otherwise this will just freeze, but I think hooking should be more or less safe
            // POTENTIAL TODO? : Don't initialize hooks from DllMain. Fuck knows how else
            WaitForSingleObject(remote_thread, INFINITE);
            let mut load_result = 0;
            GetExitCodeThread(remote_thread, &mut load_result);
            CloseHandle(remote_thread);
            if load_result != 0
            {
                send_log(&queue_sender, &context, "[LAUNCHER] Hooks successfuly installed!");
            }
            else
            {
                send_log(&queue_sender, &context, "[LAUNCHER] Loading the DLL failed! Hooks not installed");
                TerminateProcess(process_info.hProcess, 1);
                CloseHandle(process_info.hThread);
                CloseHandle(process_info.hProcess);
                let mut exit_code: DWORD = 0;
                GetExitCodeProcess(process_info.hProcess, &mut exit_code);
                let _ = queue_sender.send(LauncherEvent::Exited(exit_code));
                return;
            }
        }
        else
        {
            send_log(&queue_sender, &context, "[ERROR] Failed to start remote thread inside target app!");
            TerminateProcess(process_info.hProcess, 1);
            CloseHandle(process_info.hThread);
            CloseHandle(process_info.hProcess);
            let _ = queue_sender.send(LauncherEvent::Exited(1));
            context.request_repaint();
            return;
        }
        
        send_log(&queue_sender, &context, "[LAUNCHER] DLL injected, resuming main thread...");
        ResumeThread(process_info.hThread);

        WaitForSingleObject(process_info.hProcess, INFINITE);
        let mut exit_code: DWORD = 0;
        GetExitCodeProcess(process_info.hProcess, &mut exit_code);
        CloseHandle(process_info.hThread);
        CloseHandle(process_info.hProcess);
        let _ = queue_sender.send(LauncherEvent::Exited(exit_code));
        context.request_repaint();
    }
}

#[derive(PartialEq)]
enum Tab
{
    Patches,
    Console
}

#[derive(PartialEq)]
enum WindowMode
{
    Auto
}

struct LauncherGui
{
    game_running: bool,
    game_path: String,
    tab: Tab,
    resolution_index: usize,
    resolution_x: u32,
    resolution_y: u32,
    window_mode: WindowMode,
    // Patch toggles
    skip_trailers: bool,
    center_zoom: bool,
    dx11_wrapper: bool,
    in_game_resolution: bool,
    transparent_shadows: bool,
    transparent_ui: bool,
    patch_filter: String,
    logs: Vec<String>,
    log_receiver: Option<Receiver<LauncherEvent>>,
}

impl LauncherGui
{
    fn new(creation_context: &eframe::CreationContext<'_>) -> Self
    {
        let visuals = egui::Visuals::dark();

        creation_context.egui_ctx.set_theme(egui::Theme::Dark);
        creation_context.egui_ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
        creation_context.egui_ctx.set_visuals_of(egui::Theme::Light, visuals);

        let initial_path = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|dir| dir.to_string_lossy().into_owned()))
            .filter(|dir| is_valid_game_folder(dir))
            .unwrap_or_default();

        Self {
            game_running: false,
            game_path: initial_path,
            tab: Tab::Patches,
            resolution_index: 1,
            resolution_x: 1920,
            resolution_y: 1080,
            window_mode: WindowMode::Auto,
            skip_trailers: true,
            center_zoom: true,
            dx11_wrapper: true,
            in_game_resolution: true,
            transparent_shadows: true,
            transparent_ui: true,
            patch_filter: String::new(),
            logs: vec![String::from("Console Started")],
            log_receiver: None
        }
    }

    fn draw_top_panel(&mut self, ui: &mut egui::Ui)
    {
        egui::Panel::top("header").show(ui, |ui|
        {
            ui.add_space(4.0);
            ui.add_space(6.0);
            ui.add_enabled_ui(!self.game_running, |ui|
            {
                ui.horizontal(|ui|
                {
                    ui.selectable_value(&mut self.tab, Tab::Patches, "Patches");
                    ui.selectable_value(&mut self.tab, Tab::Console, "Console");
                });
            });
            ui.add_space(2.0);
        });
    }

    fn draw_main_panel(&mut self, ui: &mut egui::Ui)
    {
        egui::CentralPanel::default().show(ui, |ui|
        {
            if self.game_running
            {
                self.tab = Tab::Console
            }
            match self.tab
            {
                Tab::Patches => { self.draw_patches_tab(ui); }
                Tab::Console => { self.draw_console_tab(ui); }
            }
        });
    }

    fn draw_bottom_panel(&mut self, ui: &mut egui::Ui)
    {
        egui::Panel::bottom("footer").show(ui, |ui|
        {
            ui.add_space(4.0);
            let valid_path = is_valid_game_folder(&self.game_path);

            ui.horizontal(|ui|
            {
                ui.label("Game Folder:");
                let browse_w = 76.0;
                let text_w = (ui.available_width() - browse_w - ui.spacing().item_spacing.x).max(80.0);
                ui.add_enabled(
                    !self.game_running,
                    egui::TextEdit::singleline(&mut self.game_path)
                        .desired_width(text_w)
                        .hint_text("Select Settlers 4 Gold folder..."),
                );
                if ui.add_enabled(!self.game_running, egui::Button::new("Browse...")).clicked()
                {
                    if let Some(picked) = pick_game_folder()
                    {
                        self.game_path = picked;
                    }
                }
            });

            ui.vertical_centered(|ui|
            {
                if self.game_path.trim().is_empty()
                {
                    ui.label(egui::RichText::new("Select the Settlers 4 Gold root folder (contains Exe\\S4_Main.exe)").small().weak());
                }
                else if valid_path
                {
                    ui.label(egui::RichText::new("Valid Settlers 4 folder (Exe\\S4_Main.exe found)").color(egui::Color32::from_rgb(120, 210, 140)));
                }
                else
                {
                    ui.label(egui::RichText::new("Invalid folder: Exe\\S4_Main.exe not found").color(egui::Color32::from_rgb(235, 100, 100)));
                }
            });

            ui.add_space(4.0);
            ui.horizontal(|ui|
            {
                let reset_width = 72.0;
                let launch_width = 176.0;
                let spacing = ui.spacing().item_spacing.x;
                let total_width = reset_width + spacing + launch_width;
                ui.add_space(((ui.available_width() - total_width) * 0.5).max(0.0));

                let label = if self.game_running
                {
                    "GAME RUNNING..."
                }
                else
                {
                    "LAUNCH SETTLERS 4"
                };
    
                let reset_btn = egui::Button::new(egui::RichText::new("Reset"))
                .min_size(egui::vec2(reset_width, 28.0))
                .corner_radius(6.0);
    
                let launch_btn = egui::Button::new(egui::RichText::new(label))
                .min_size(egui::vec2(launch_width, 28.0))
                .corner_radius(6.0);

                if ui.add_enabled(!self.game_running, reset_btn).clicked()
                {

                }
    
                if ui.add_enabled(!self.game_running && valid_path, launch_btn).clicked()
                {
                    let (sender, receiver) = mpsc::channel();
                    self.log_receiver = Some(receiver);
                    self.game_running = true;
                    self.tab = Tab::Console;
                    let ctx = ui.ctx().clone();
                    let settings = LauncherSettings {
                        resolution_height: self.resolution_y,
                        resolution_width: self.resolution_x,
                        dx11_presenter: self.dx11_wrapper,
                        in_game_resolution: self.in_game_resolution,
                        center_zoom: self.center_zoom,
                        skip_intro_trailers: self.skip_trailers,
                        transparent_shadows: self.transparent_shadows,
                        transparent_ui: self.transparent_ui
                    };
                    std::thread::spawn(move || launch_game(settings, sender, ctx));
                }
            });
            ui.add_space(4.0);
        });
    }

    fn draw_patches_tab(&mut self, ui: &mut egui::Ui)
    {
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
                        .selected_text(resolutions[self.resolution_index].0)
                        .show_ui(ui, |ui|
                        {
                            for (i, (label, _, _)) in resolutions.iter().enumerate()
                            {
                                ui.selectable_value(&mut self.resolution_index, i, *label);
                            }
                        });

                    if self.resolution_index == resolutions.len() - 1
                    {
                        ui.horizontal(|ui|
                        {
                            ui.label("Custom:");
                            ui.add(egui::DragValue::new(&mut self.resolution_x).range(640..=7680).suffix(" px"));
                            ui.label("×");
                            ui.add(egui::DragValue::new(&mut self.resolution_y).range(480..=4320).suffix(" px"));
                        });
                    }
                    else
                    {
                        self.resolution_x = resolutions[self.resolution_index].1;
                        self.resolution_y = resolutions[self.resolution_index].2;
                    }

                    ui.add_space(6.0);
                    ui.label("Window Mode");
                    ui.horizontal(|ui|
                    {
                        ui.radio_value(&mut self.window_mode, WindowMode::Auto, "Auto");
                        ui.label("Change window mode in game with F11");
                    });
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
                    if matches("DX11 Present Wrapper")
                    {
                        Self::toggle_row(
                            ui,
                            "DX11 Present Wrapper",
                            "Hooks DirectDraw and presents via D3D11",
                            &mut self.dx11_wrapper,
                        );
                    }
                    if matches("In Game Resolution")
                    {
                        Self::toggle_row(
                            ui,
                            "In Game Resolution",
                            "Modifies resolution in game",
                            &mut self.in_game_resolution
                        );
                    }
                    if matches("Center Zoom Fix")
                    {
                        Self::toggle_row(
                            ui,
                            "Center Zoom Fix",
                            "Makes zoom centered on screen",
                            &mut self.center_zoom
                        );
                    }
                    if matches("Skip Intro Trailers")
                    {
                        Self::toggle_row(
                            ui,
                            "Skip Intro Trailers",
                            "Disables into trailers",
                            &mut self.skip_trailers
                        );
                    }
                    if matches("Transparent shadows")
                    {
                        Self::toggle_row(
                            ui,
                            "Transparent shadows",
                            "Enables shadow transparency instead of dithering",
                            &mut self.transparent_shadows
                        );
                    }
                    if matches("Transparent UI")
                    {
                        Self::toggle_row(
                            ui,
                            "Transparent UI",
                            "Enables UI transparency instead of dithering",
                            &mut self.transparent_ui
                        );
                    }
                });
            });
        });
    }

    fn draw_console_tab(&mut self, ui: &mut egui::Ui)
    {
        ui.horizontal(|ui|
        {
            ui.heading("Launcher Log");
            if ui.button("Export Log").clicked()
            {
                let path = std::env::current_exe()
                    .ok()
                    .and_then(|mut p|
                    {
                        p.pop();
                        Some(p.join("s4_launcher_log.txt"))
                    })
                    .unwrap_or_else(|| std::path::PathBuf::from("s4_launcher_log.txt"));
                let content = self.logs.join("\n");
                match std::fs::write(&path, content)
                {
                    Ok(()) => self.logs.push(format!("[LAUNCHER] Exported log to {}", path.display())),
                    Err(e) => self.logs.push(format!("[ERROR] Failed to export log: {e}")),
                }
            }
        });
        ui.add_space(4.0);
        egui::Frame::dark_canvas(ui.style()).show(ui, |ui|
        {
            egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui|
            {
                ui.set_min_width(ui.available_width());
                for line in &self.logs
                {
                    ui.label(egui::RichText::new(line).monospace().size(12.0));
                }
            });
        });
    }

    fn toggle_row(ui: &mut egui::Ui, title: &str, desc: &str, value: &mut bool)
    {
        ui.horizontal(|ui|
        {
            let desired = egui::vec2(38.0, 20.0);
            let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
            if resp.clicked()
            {
                *value = !*value;
            }

            let how_on = ui.ctx().animate_bool_responsive(resp.id, *value);
            let bg = egui::Color32::from_rgb(50, 50, 50).lerp_to_gamma(egui::Color32::from_rgb(100, 100, 100), how_on);
            ui.painter().rect_filled(rect, 10.0, bg);
            let knob_x = egui::lerp((rect.left() + 10.0)..=(rect.right() - 10.0), how_on);
            ui.painter().circle_filled(egui::pos2(knob_x, rect.center().y), 7.5, egui::Color32::WHITE);

            ui.vertical(|ui|
            {
                ui.strong(title);
                ui.label(egui::RichText::new(desc));
            });
        });
        ui.add_space(4.0);
    }
}

impl eframe::App for LauncherGui
{
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame)
    {
        let mut exited_code = None;
        if let Some(receiver) = &self.log_receiver
        {
            while let Ok(ev) = receiver.try_recv()
            {
                match ev
                {
                    LauncherEvent::Log(line) => self.logs.push(line),
                    LauncherEvent::Exited(code) => exited_code = Some(code),
                }
            }
        }
        if let Some(code) = exited_code
        {
            self.game_running = false;
            self.log_receiver = None;
            self.logs.push(format!("[LAUNCHER] S4_Main.exe exited with code {code}"));
        }

        self.draw_top_panel(ui);
        self.draw_bottom_panel(ui);
        self.draw_main_panel(ui);
    }
}

fn main()
{
    let mut native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_resizable(false)
            .with_inner_size([700.0, 500.0])
            .with_min_inner_size([700.0, 500.0]),
        centered: true,
        ..Default::default()
    };
    native_options.glow_options.vsync = false;

    let _ = eframe::run_native(
        "Settlers IV Gold Launcher",
        native_options,
        Box::new(|cc| Ok(Box::new(LauncherGui::new(cc)))),
    );
}