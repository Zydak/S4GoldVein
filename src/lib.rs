#![cfg_attr(debug_assertions, allow(dead_code, unused_variables, unused_imports))]

mod campaigns;
mod direct3d11_presenter;
mod direct3d11_wrapper;
mod game_speed;
mod in_game_hd;
mod transparency;
mod utility;

use ilhook::x86::{CallbackOption, HookFlags, HookPoint, HookType, Hooker, Registers};
use std::{
    ffi::{CStr, c_void},
    ptr::null_mut,
    sync::OnceLock,
};
use utility::*;

const STD_OUTPUT_HANDLE: DWORD = 0xFFFF_FFF5; // -11i32 as u32
const INVALID_HANDLE_VALUE: HANDLE = (-1isize) as HANDLE;
const _IONBF: i32 = 4;

#[repr(C)]
#[allow(non_snake_case)]
struct SYSTEM_INFO {
    wProcessorArchitecture: u16,
    wReserved: u16,
    dwPageSize: u32,
    lpMinimumApplicationAddress: *mut c_void,
    lpMaximumApplicationAddress: *mut c_void,
    dwActiveProcessorMask: usize,
    dwNumberOfProcessors: u32,
    dwProcessorType: u32,
    dwAllocationGranularity: u32,
    wProcessorLevel: u16,
    wProcessorRevision: u16,
}

#[repr(C)]
#[allow(non_snake_case)]
struct MEMORYSTATUSEX {
    dwLength: u32,
    dwMemoryLoad: u32,
    ullTotalPhys: u64,
    ullAvailPhys: u64,
    ullTotalPageFile: u64,
    ullAvailPageFile: u64,
    ullTotalVirtual: u64,
    ullAvailVirtual: u64,
    ullAvailExtendedVirtual: u64,
}

#[repr(C)]
#[allow(non_snake_case)]
struct RTL_OSVERSIONINFOW {
    dwOSVersionInfoSize: u32,
    dwMajorVersion: u32,
    dwMinorVersion: u32,
    dwBuildNumber: u32,
    dwPlatformId: u32,
    szCSDVersion: [u16; 128],
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetStdHandle(nStdHandle: DWORD) -> HANDLE;
    fn GetProcAddress(hModule: HINSTANCE, lpProcName: LPCSTR) -> *mut c_void;
    fn GetSystemInfo(lpSystemInfo: *mut SYSTEM_INFO);
    fn GlobalMemoryStatusEx(lpBuffer: *mut MEMORYSTATUSEX) -> BOOL;
    fn SearchPathA(
        lpPath: LPCSTR,
        lpFileName: LPCSTR,
        lpExtension: LPCSTR,
        nBufferLength: DWORD,
        lpBuffer: *mut u8,
        lpFilePart: *mut *mut u8,
    ) -> DWORD;
}

static OUTPUT_DEBUG_STRING_HOOK: OnceLock<usize> = OnceLock::new();

unsafe extern "cdecl" fn on_output_debug_string_a(regs: *mut Registers, _user_data: usize) {
    unsafe {
        let esp = (*regs).esp as *const usize;
        let msg_ptr = *esp.add(1) as *const i8;
        if !msg_ptr.is_null() {
            let msg = CStr::from_ptr(msg_ptr).to_string_lossy();
            let trimmed = msg.trim_end_matches(&['\r', '\n'][..]);
            if !trimmed.is_empty() {
                println!("[DBG] {trimmed}");
            }
        }
    }
}

fn setup_output_redirect() {
    unsafe {
        // Only allocate a standalone console if launched without an inherited stdout pipe.
        let std_out = GetStdHandle(STD_OUTPUT_HANDLE);
        if std_out.is_null() || std_out == INVALID_HANDLE_VALUE {
            let _ = AllocConsole();
            println!(
                "[WARN] No inherited stdout pipe detected; allocated standalone console window"
            );
        }

        // Disable MSVCRT/UCRT block-buffering on stdout so C printf() flushes immediately to pipes.
        type SetvbufFn = unsafe extern "cdecl" fn(*mut c_void, *mut u8, i32, usize) -> i32;
        let msvcrt = GetModuleHandleA(b"msvcrt.dll\0".as_ptr());
        if !msvcrt.is_null() {
            let iob_func = GetProcAddress(msvcrt, b"__iob_func\0".as_ptr());
            let setvbuf = GetProcAddress(msvcrt, b"setvbuf\0".as_ptr());
            if !iob_func.is_null() && !setvbuf.is_null() {
                let iob_fn: unsafe extern "cdecl" fn() -> *const u8 = std::mem::transmute(iob_func);
                let setvbuf_fn: SetvbufFn = std::mem::transmute(setvbuf);
                // On 32-bit msvcrt.dll, sizeof(FILE) == 32; index 1 is stdout.
                let stdout_file = iob_fn().add(32) as *mut c_void;
                setvbuf_fn(stdout_file, null_mut(), _IONBF, 0);
            } else {
                println!(
                    "[WARN] Could not resolve __iob_func/setvbuf in msvcrt.dll; C printf output may buffer"
                );
            }
        } else {
            println!("[WARN] msvcrt.dll not loaded at DllMain time");
        }

        // UCRT (optional; not always pre-loaded on clean Windows setups)
        let ucrt = GetModuleHandleA(b"ucrtbase.dll\0".as_ptr());
        if !ucrt.is_null() {
            let iob_func = GetProcAddress(ucrt, b"__acrt_iob_func\0".as_ptr());
            let setvbuf = GetProcAddress(ucrt, b"setvbuf\0".as_ptr());
            if !iob_func.is_null() && !setvbuf.is_null() {
                let iob_fn: unsafe extern "cdecl" fn(u32) -> *mut c_void =
                    std::mem::transmute(iob_func);
                let setvbuf_fn: SetvbufFn = std::mem::transmute(setvbuf);
                let stdout_file = iob_fn(1);
                if !stdout_file.is_null() {
                    setvbuf_fn(stdout_file, null_mut(), _IONBF, 0);
                }
            } else {
                println!("[WARN] Could not resolve __acrt_iob_func/setvbuf in ucrtbase.dll");
            }
        }

        // Older Windows games very often log through OutputDebugStringA (including Settlers 4),
        // so hook that call and forward it to the launcher pipe with println!.
        let k32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
        if !k32.is_null() {
            let ods = GetProcAddress(k32, b"OutputDebugStringA\0".as_ptr());
            if !ods.is_null() {
                match Hooker::new(
                    ods as usize,
                    HookType::JmpBack(on_output_debug_string_a),
                    CallbackOption::None,
                    0,
                    HookFlags::empty(),
                )
                .hook()
                {
                    Ok(hook) => {
                        let _ =
                            OUTPUT_DEBUG_STRING_HOOK.set(Box::into_raw(Box::new(hook)) as usize);
                    }
                    Err(error) => {
                        println!("[WARN] Failed to hook kernel32!OutputDebugStringA: {error}");
                    }
                }
            } else {
                println!("[WARN] kernel32!OutputDebugStringA export not found");
            }
        }
    }
}

fn log_system_diagnostics(settings: &LauncherSettings) {
    unsafe {
        println!("[SYS] === Settlers 4 Mod Environment Report ===");
        println!("[SYS] Settings: {:?}", settings);
        if let Ok(cwd) = std::env::current_dir() {
            println!("[SYS] Working directory: {}", cwd.display());
        }

        // OS / Wine detection via ntdll.dll (already loaded in every Windows process; safe in DllMain)
        let ntdll = GetModuleHandleA(b"ntdll.dll\0".as_ptr());
        if !ntdll.is_null() {
            let wine_ver_ptr = GetProcAddress(ntdll, b"wine_get_version\0".as_ptr());
            if !wine_ver_ptr.is_null() {
                type WineGetVersionFn = unsafe extern "cdecl" fn() -> *const i8;
                let wine_get_version: WineGetVersionFn = std::mem::transmute(wine_ver_ptr);
                let ver_cstr = wine_get_version();
                if !ver_cstr.is_null() {
                    println!(
                        "[SYS] Wine detected: {}",
                        CStr::from_ptr(ver_cstr).to_string_lossy()
                    );
                }
            }

            let rtl_ver_ptr = GetProcAddress(ntdll, b"RtlGetVersion\0".as_ptr());
            if !rtl_ver_ptr.is_null() {
                type RtlGetVersionFn = unsafe extern "system" fn(*mut RTL_OSVERSIONINFOW) -> i32;
                let rtl_get_version: RtlGetVersionFn = std::mem::transmute(rtl_ver_ptr);
                let mut info: RTL_OSVERSIONINFOW = std::mem::zeroed();
                info.dwOSVersionInfoSize = std::mem::size_of::<RTL_OSVERSIONINFOW>() as u32;
                if rtl_get_version(&mut info) == 0 {
                    let csd_end = info
                        .szCSDVersion
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(info.szCSDVersion.len());
                    let csd = String::from_utf16_lossy(&info.szCSDVersion[..csd_end]);
                    println!(
                        "[SYS] Windows version: {}.{}.{} {}",
                        info.dwMajorVersion, info.dwMinorVersion, info.dwBuildNumber, csd
                    );
                }
            }
        }

        let mut sys_info: SYSTEM_INFO = std::mem::zeroed();
        GetSystemInfo(&mut sys_info);
        println!(
            "[SYS] CPU: {} logical cores (arch={}, page_size={})",
            sys_info.dwNumberOfProcessors, sys_info.wProcessorArchitecture, sys_info.dwPageSize
        );

        let mut mem_status: MEMORYSTATUSEX = std::mem::zeroed();
        mem_status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        if GlobalMemoryStatusEx(&mut mem_status) != 0 {
            println!(
                "[SYS] RAM: {} MB free / {} MB total ({}% load)",
                mem_status.ullAvailPhys / (1024 * 1024),
                mem_status.ullTotalPhys / (1024 * 1024),
                mem_status.dwMemoryLoad
            );
        }

        // Loaded game & runtime modules
        for (c_name, label) in [
            (&b"S4_Main.exe\0"[..], "S4_Main.exe"),
            (&b"GfxEngine.dll\0"[..], "GfxEngine.dll"),
            (&b"GuiEngine2.dll\0"[..], "GuiEngine2.dll"),
            (&b"DDRAW.dll\0"[..], "DDRAW.dll"),
            (&b"msvcrt.dll\0"[..], "msvcrt.dll"),
            (&b"ucrtbase.dll\0"[..], "ucrtbase.dll"),
        ] {
            let h = GetModuleHandleA(c_name.as_ptr());
            if h.is_null() {
                println!("[SYS] Module {label}: <not loaded>");
            } else {
                let path = get_module_path(h).unwrap_or_else(|| "<unknown path>".into());
                println!(
                    "[SYS] Module {label}: base={:#010X}, path={}",
                    h as usize, path
                );
            }
        }

        // Check availability of system DLLs on SearchPath without calling LoadLibrary inside DllMain
        for (c_name, label) in [
            (&b"d3d11.dll\0"[..], "d3d11.dll"),
            (&b"dxgi.dll\0"[..], "dxgi.dll"),
            (&b"ddraw.dll\0"[..], "ddraw.dll"),
        ] {
            let mut buf = [0u8; 512];
            let mut file_part: *mut u8 = null_mut();
            let len = SearchPathA(
                null_mut(),
                c_name.as_ptr(),
                null_mut(),
                buf.len() as DWORD,
                buf.as_mut_ptr(),
                &mut file_part,
            ) as usize;
            if len > 0 {
                let path = String::from_utf8_lossy(&buf[..len.min(buf.len())]);
                println!("[SYS] SearchPath {label}: FOUND -> {path}");
            } else {
                println!(
                    "[SYS] SearchPath {label}: MISSING! ({})",
                    std::io::Error::last_os_error()
                );
            }
        }
        println!("[SYS] =========================================");
    }
}

fn disable_intro_videos() -> Result<(), Box<dyn std::error::Error>> {
    let main_base = require_module(b"S4_Main.exe\0", "S4_Main.exe")?;
    return write_text_section(
        main_base + S4_MAIN_STARTUP_INTRO_TRAILERS_GATE_JUMP,
        &[0xE9, 0xAE, 0x00, 0x00, 0x00, 0x90],
        Some(&[0x0F, 0x85, 0xAD, 0x00, 0x00, 0x00]),
    );
}

fn get_launcher_settings() -> Result<LauncherSettings, Box<dyn std::error::Error>> {
    let mut settings: LauncherSettings = LauncherSettings::default();

    if let Ok(width) = std::env::var("S4_RES_W") {
        settings.resolution_width = width.parse()?;
    }
    if let Ok(height) = std::env::var("S4_RES_H") {
        settings.resolution_height = height.parse()?;
    }
    if let Ok(window_mode) = std::env::var("S4_WINDOW_MODE") {
        settings.window_mode = match window_mode.trim().to_ascii_lowercase().as_str() {
            "windowed" => WindowMode::Windowed,
            "borderless" => WindowMode::Borderless,
            _ => WindowMode::Auto,
        };
    }
    if let Ok(dx11) = std::env::var("S4_DX11_PRESENTER") {
        settings.dx11_presenter = dx11.parse()?;
    }
    if let Ok(in_game_resolution) = std::env::var("S4_IN_GAME_RESOLUTION") {
        settings.in_game_resolution = in_game_resolution.parse()?;
    }
    if let Ok(center_zoom) = std::env::var("S4_CENTER_ZOOM") {
        settings.center_zoom = center_zoom.parse()?;
    }
    if let Ok(skip_intro_trailers) = std::env::var("S4_SKIP_TRAILERS") {
        settings.skip_intro_trailers = skip_intro_trailers.parse()?;
    }
    if let Ok(transparent_shadows) = std::env::var("S4_TRANSPARENT_SHADOWS") {
        settings.transparent_shadows = transparent_shadows.parse()?;
    }
    if let Ok(transparent_ui) = std::env::var("S4_TRANSPARENT_UI") {
        settings.transparent_ui = transparent_ui.parse()?;
    }
    if let Ok(unlock_campaigns) = std::env::var("S4_UNLOCK_CAMPAIGNS") {
        settings.unlock_campaigns = unlock_campaigns.parse()?;
    }
    settings.campaign_unlock_counts = CAMPAIGN_MAX_MISSIONS;
    if let Ok(counts_str) = std::env::var("S4_CAMPAIGN_COUNTS") {
        let parts: Vec<&str> = counts_str.split(',').collect();
        if parts.len() != CAMPAIGN_COUNT {
            return Err(format!(
                "S4_CAMPAIGN_COUNTS expected {CAMPAIGN_COUNT} values, got {}",
                parts.len()
            )
            .into());
        }
        for (i, part) in parts.iter().enumerate() {
            settings.campaign_unlock_counts[i] = part.trim().parse()?;
        }
    }

    return Ok(settings);
}

fn set_up_hooks() -> Result<(), Box<dyn std::error::Error>> {
    setup_output_redirect();
    let settings =
        get_launcher_settings().map_err(|e| format!("Invalid launcher settings env vars: {e}"))?;
    log_system_diagnostics(&settings);

    if settings.skip_intro_trailers {
        println!("[DLL] Step: disable_intro_videos");
        disable_intro_videos().map_err(|e| format!("disable_intro_videos failed: {e}"))?;
    }
    if settings.unlock_campaigns {
        println!("[DLL] Step: install_campaign_unlocks");
        campaigns::install_campaign_unlocks(&settings)
            .map_err(|e| format!("install_campaign_unlocks failed: {e}"))?;
    }
    println!("[DLL] Step: install_game_speed");
    game_speed::install_game_speed().map_err(|e| format!("install_game_speed failed: {e}"))?;
    if settings.in_game_resolution {
        println!("[DLL] Step: install_in_game_hd");
        in_game_hd::install_in_game_hd(&settings)
            .map_err(|e| format!("install_in_game_hd failed: {e}"))?;
    }
    if settings.transparent_shadows || settings.transparent_ui {
        println!("[DLL] Step: install_transparency_no_dither");
        transparency::install_transparency_no_dither(&settings)
            .map_err(|e| format!("install_transparency_no_dither failed: {e}"))?;
    }

    if settings.dx11_presenter {
        println!("[DLL] Step: install_direct3d11_display_wrapper");
        direct3d11_wrapper::install_direct3d11_display_wrapper(&settings)
            .map_err(|e| format!("install_direct3d11_display_wrapper failed: {e}"))?;
    }

    return Ok(());
}

#[unsafe(export_name = "init_mod")]
pub unsafe extern "system" fn init_mod(_param: LPVOID) -> DWORD {
    std::panic::set_hook(Box::new(|info| {
        println!("[PANIC] {info}");
        let _ = std::io::Write::flush(&mut std::io::stdout());
    }));

    let result = match set_up_hooks() {
        Ok(_) => {
            println!("[DLL] Hooks installed successfully!");
            0
        }
        Err(error) => {
            println!("[DLL] FATAL: Failed to install hooks: {error}");
            1
        }
    };

    let _ = std::io::Write::flush(&mut std::io::stdout());
    return result;
}

#[unsafe(no_mangle)]
#[allow(non_snake_case)]
unsafe extern "system" fn DllMain(
    _hinst_dll: HINSTANCE,
    fdw_reason: DWORD,
    _lpv_reserved: LPVOID,
) -> BOOL {
    // Keep DllMain minimal to avoid running hooks/Win32 setup inside OS loader lock,
    // the launcher invokes exported init_mod in a separate thread after LoadLibraryW returns
    // so there won't be any deadlocks
    let _ = fdw_reason;
    return 1;
}
