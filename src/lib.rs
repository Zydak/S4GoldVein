#![cfg_attr(debug_assertions, allow(dead_code, unused_variables, unused_imports))]

mod utility;
mod transparency;
mod in_game_hd;
mod direct3d11_presenter;
mod direct3d11_wrapper;

use std::{ffi::{CStr, c_void}, ptr::null_mut, sync::OnceLock};
use ilhook::x86::{CallbackOption, HookFlags, HookPoint, HookType, Hooker, Registers};
use utility::*;

const STD_OUTPUT_HANDLE: DWORD = 0xFFFF_FFF5; // -11i32 as u32
const INVALID_HANDLE_VALUE: HANDLE = (-1isize) as HANDLE;
const _IONBF: i32 = 4;

#[link(name = "kernel32")]
unsafe extern "system"
{
    fn GetStdHandle(nStdHandle: DWORD) -> HANDLE;
    fn GetProcAddress(hModule: HINSTANCE, lpProcName: LPCSTR) -> *mut c_void;
}

static OUTPUT_DEBUG_STRING_HOOK: OnceLock<usize> = OnceLock::new();

unsafe extern "cdecl" fn on_output_debug_string_a(regs: *mut Registers, _user_data: usize)
{
    unsafe
    {
        let esp = (*regs).esp as *const usize;
        let msg_ptr = *esp.add(1) as *const i8;
        if !msg_ptr.is_null()
        {
            let msg = CStr::from_ptr(msg_ptr).to_string_lossy();
            let trimmed = msg.trim_end_matches(&['\r', '\n'][..]);
            if !trimmed.is_empty()
            {
                println!("[DBG] {trimmed}");
            }
        }
    }
}

fn setup_output_redirect()
{
    unsafe
    {
        // Only allocate a standalone console if we weren't launched with an inherited stdout/pipe.
        let std_out = GetStdHandle(STD_OUTPUT_HANDLE);
        if std_out.is_null() || std_out == INVALID_HANDLE_VALUE
        {
            AllocConsole();
        }

        // Disable MSVCRT/UCRT block-buffering on stdout so C printf() flushes immediately to pipes.
        type SetvbufFn = unsafe extern "cdecl" fn(*mut c_void, *mut u8, i32, usize) -> i32;
        let msvcrt = GetModuleHandleA(b"msvcrt.dll\0".as_ptr());
        if !msvcrt.is_null()
        {
            let iob_func = GetProcAddress(msvcrt, b"__iob_func\0".as_ptr());
            let setvbuf = GetProcAddress(msvcrt, b"setvbuf\0".as_ptr());
            if !iob_func.is_null() && !setvbuf.is_null()
            {
                let iob_fn: unsafe extern "cdecl" fn() -> *const u8 = std::mem::transmute(iob_func);
                let setvbuf_fn: SetvbufFn = std::mem::transmute(setvbuf);
                // On 32-bit msvcrt.dll, sizeof(FILE) == 32; index 1 is stdout.
                let stdout_file = iob_fn().add(32) as *mut c_void;
                setvbuf_fn(stdout_file, null_mut(), _IONBF, 0);
            }
        }

        // same in ucrtbase.dll
        let ucrt = GetModuleHandleA(b"ucrtbase.dll\0".as_ptr());
        if !ucrt.is_null()
        {
            let iob_func = GetProcAddress(ucrt, b"__acrt_iob_func\0".as_ptr());
            let setvbuf = GetProcAddress(ucrt, b"setvbuf\0".as_ptr());
            if !iob_func.is_null() && !setvbuf.is_null()
            {
                let iob_fn: unsafe extern "cdecl" fn(u32) -> *mut c_void = std::mem::transmute(iob_func);
                let setvbuf_fn: SetvbufFn = std::mem::transmute(setvbuf);
                let stdout_file = iob_fn(1);
                if !stdout_file.is_null()
                {
                    setvbuf_fn(stdout_file, null_mut(), _IONBF, 0);
                }
            }
        }

        // Older windows game very oftern log throug OutputDebugStringA (including settlers)
        // so hook that call and redirect to a normal output stream with println
        let k32 = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
        if !k32.is_null()
        {
            let ods = GetProcAddress(k32, b"OutputDebugStringA\0".as_ptr());
            if !ods.is_null()
            {
                if let Ok(hook) = Hooker::new(
                    ods as usize,
                    HookType::JmpBack(on_output_debug_string_a),
                    CallbackOption::None,
                    0,
                    HookFlags::empty(),
                )
                .hook()
                {
                    let _ = OUTPUT_DEBUG_STRING_HOOK.set(Box::into_raw(Box::new(hook)) as usize);
                }
            }
        }
    }
}

fn disable_intro_videos() -> bool
{
    let main_base = unsafe { GetModuleHandleA(b"S4_Main.exe\0".as_ptr()) } as usize;
    return write_text_section(main_base + S4_MAIN_STARTUP_INTRO_TRAILERS_GATE_JUMP, &[0xE9, 0xAE, 0x00, 0x00, 0x00, 0x90]);
}

fn get_launcher_settings() -> Result<LauncherSettings, Box<dyn std::error::Error>>
{
    let mut settings: LauncherSettings = LauncherSettings::default();

    if let Ok(width) = std::env::var("S4_RES_W")
    {
        settings.resolution_width = width.parse()?;
    }
    if let Ok(height) = std::env::var("S4_RES_H")
    {
        settings.resolution_height = height.parse()?;
    }
    if let Ok(dx11) = std::env::var("S4_DX11_PRESENTER")
    {
        settings.dx11_presenter = dx11.parse()?;
    }
    if let Ok(in_game_resolution) = std::env::var("S4_IN_GAME_RESOLUTION")
    {
        settings.in_game_resolution = in_game_resolution.parse()?;
    }
    if let Ok(center_zoom) = std::env::var("S4_CENTER_ZOOM")
    {
        settings.center_zoom = center_zoom.parse()?;
    }
    if let Ok(skip_intro_trailers) = std::env::var("S4_SKIP_TRAILERS")
    {
        settings.skip_intro_trailers = skip_intro_trailers.parse()?;
    }
    if let Ok(transparent_shadows) = std::env::var("S4_TRANSPARENT_SHADOWS")
    {
        settings.transparent_shadows = transparent_shadows.parse()?;
    }
    if let Ok(transparent_ui) = std::env::var("S4_TRANSPARENT_UI")
    {
        settings.transparent_ui = transparent_ui.parse()?;
    }

    return Ok(settings);
}

#[unsafe(no_mangle)]
#[allow(non_snake_case)]
unsafe extern "system" fn DllMain(_hinst_dll: HINSTANCE, fdw_reason: DWORD, _lpv_reserved: LPVOID) -> BOOL
{
    if fdw_reason == DLL_PROCESS_ATTACH
    {
        if let Ok(settings) = get_launcher_settings()
        {
            setup_output_redirect();
            let mut success = true;
            if settings.skip_intro_trailers
            {
                success &= disable_intro_videos();
            }
            if settings.in_game_resolution
            {
                success &= in_game_hd::install_in_game_hd(&settings);
            }
            success &= transparency::install_transparency_no_dither(&settings);

            if settings.dx11_presenter
            {
                success &= direct3d11_wrapper::install_direct3d11_display_wrapper(&settings);
            }

            // Windows API has inverted return code for whatever reason :p. 0 means error otherwise success, who tf designed this shit
            return success as i32;
        }
        else
        {
            println!("[DLL] FAILED TO LOAD LAUNCHER SETTINGS! Something got fucked up, aborting");
            return 0;
        }
    }

    return 1;
}