use crate::direct3d11_presenter::*;
use crate::utility::*;
use ilhook::x86::{HookPoint, Registers};
use std::{
    ffi::{CStr, c_void},
    mem::{replace, transmute},
    ptr::null_mut,
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicPtr, AtomicUsize, Ordering::SeqCst},
    },
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{
            GetMonitorInfoA, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
            MonitorFromPoint, MonitorFromWindow, ScreenToClient,
        },
        System::LibraryLoader::{GetProcAddress, LoadLibraryA},
        UI::WindowsAndMessaging::{
            AdjustWindowRectEx, CallWindowProcA, DefWindowProcA, GWL_STYLE, GWL_WNDPROC,
            GetClientRect, GetWindowRect, HMENU, IsIconic, IsWindowVisible, SW_SHOW,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowLongA,
            SetWindowPos, ShowWindow, WINDOW_STYLE, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
            WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_MOVE,
            WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SIZE, WM_SYSKEYDOWN, WNDPROC,
            WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_MAXIMIZEBOX, WS_OVERLAPPEDWINDOW, WS_POPUP,
            WS_THICKFRAME, WS_VISIBLE,
        },
    },
    core::{BOOL, s},
};

const VK_RETURN: usize = 0x0D;
const VK_F11: usize = 0x7A;
const SIZE_MINIMIZED: usize = 1; // wParam of WM_SIZE.

const MENU_WIDTH: i32 = 800;
const MENU_HEIGHT: i32 = 600;
const MIN_WINDOW_WIDTH: i32 = 640;
const MIN_WINDOW_HEIGHT: i32 = 480;

const STYLE_CLIP: u32 = WS_CLIPSIBLINGS.0 | WS_CLIPCHILDREN.0;
const STYLE_BORDERLESS: WINDOW_STYLE = WINDOW_STYLE(WS_POPUP.0 | STYLE_CLIP);
const STYLE_WINDOWED_RESIZABLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | STYLE_CLIP);
const STYLE_WINDOWED_FIXED: WINDOW_STYLE =
    WINDOW_STYLE((WS_OVERLAPPEDWINDOW.0 & !(WS_THICKFRAME.0 | WS_MAXIMIZEBOX.0)) | STYLE_CLIP);

#[derive(Clone, Copy, PartialEq, Eq)]
enum DisplayMode {
    // Framed window (WS_OVERLAPPEDWINDOW, minus resize/maximize).
    Windowed,
    // WS_POPUP covering the whole monitor, so DWM / Wine treat it as fullscreen without a display mode switch.
    Borderless,
}

fn display_mode_for(mode: WindowMode) -> DisplayMode {
    return if mode == WindowMode::Borderless {
        DisplayMode::Borderless
    } else {
        DisplayMode::Windowed
    };
}

struct WindowState {
    // Launcher policy. Never changes after init_window_state.
    mode: WindowMode,
    // Current display mode, either windowed or borderless, this can change in auto mode
    display: DisplayMode,
    // Client size - window size for framed windows, ignored in borderless
    client_size: (i32, i32),
    // Last known framed bounds, restored when leaving borderless (F11 toggle).
    saved_rect: Option<RECT>,
    // Last render size reported by the game, used to detect changes (checked every frame).
    last_render_size: (u32, u32),
    // Fixed modes only: set once the window has been shown with its final style and size.
    revealed: bool,
}

impl WindowState {
    const fn new() -> Self {
        return Self {
            mode: WindowMode::Auto,
            display: DisplayMode::Windowed,
            client_size: (MENU_WIDTH, MENU_HEIGHT),
            saved_rect: None,
            last_render_size: (0, 0),
            revealed: false,
        };
    }
}

// Maps between real client pixels (what Windows reports) and the game's internal render surface.
struct Geometry {
    // Where the game picture sits inside the client area: (left, top, width, height). Black bars are outside of it.
    viewport: (i32, i32, i32, i32),
    internal_size: (i32, i32),
    // Most recent cursor warp (camera drag), kept so reading the cursor back gives the exact same internal position
    // instead of drifting by 1px per rounding.
    last_warp: Option<CursorWarp>,
}

#[derive(Clone, Copy)]
struct CursorWarp {
    client: (i32, i32),
    internal: (i32, i32),
}

impl Geometry {
    const fn new() -> Self {
        return Self {
            viewport: (0, 0, MENU_WIDTH, MENU_HEIGHT),
            internal_size: (MENU_WIDTH, MENU_HEIGHT),
            last_warp: None,
        };
    }

    fn is_usable(&self) -> bool {
        return self.viewport.2 > 0
            && self.viewport.3 > 0
            && self.internal_size.0 > 0
            && self.internal_size.1 > 0;
    }

    fn publish_frame(&mut self, viewport: (i32, i32, i32, i32), internal_size: (i32, i32)) {
        if self.viewport != viewport || self.internal_size != internal_size {
            self.last_warp = None;
        }
        self.viewport = viewport;
        self.internal_size = internal_size;
    }

    // Real client pixels -> game coordinates (clamped to the picture, so black bars map to the nearest edge).
    fn client_to_internal(&self, client_x: i32, client_y: i32) -> (i32, i32) {
        if !self.is_usable() {
            return (client_x, client_y);
        }

        if let Some(warp) = self.last_warp {
            if warp.client == (client_x, client_y) {
                return warp.internal;
            }
        }

        let (left, top, width, height) = self.viewport;
        let (internal_w, internal_h) = self.internal_size;
        let x = scale((client_x - left).clamp(0, width - 1), width, internal_w);
        let y = scale((client_y - top).clamp(0, height - 1), height, internal_h);
        return (x.clamp(0, internal_w - 1), y.clamp(0, internal_h - 1));
    }

    // Game coordinates -> real client pixels. Remembers the pair for client_to_internal.
    fn internal_to_client_and_remember(&mut self, internal_x: i32, internal_y: i32) -> (i32, i32) {
        if !self.is_usable() {
            return (internal_x, internal_y);
        }

        let (left, top, width, height) = self.viewport;
        let (internal_w, internal_h) = self.internal_size;
        let x = internal_x.clamp(0, internal_w - 1);
        let y = internal_y.clamp(0, internal_h - 1);
        let client = (
            left + scale(x, internal_w, width),
            top + scale(y, internal_h, height),
        );
        self.last_warp = Some(CursorWarp {
            client,
            internal: (x, y),
        });
        return client;
    }
}

// (value * to / from), rounded to nearest.
fn scale(value: i32, from: i32, to: i32) -> i32 {
    return ((value as i64 * to as i64 + from as i64 / 2) / from as i64) as i32;
}

static WINDOW: Mutex<WindowState> = Mutex::new(WindowState::new());
static GEOMETRY: Mutex<Geometry> = Mutex::new(Geometry::new());
static PRESENTER: Mutex<Option<Direct3D11Presenter>> = Mutex::new(None);

// Our HWND (as usize) and the game's original WndProc that we subclassed.
static GAME_WINDOW: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_WNDPROC: AtomicUsize = AtomicUsize::new(0);

// Raised while we change style/size ourselves, so the resulting WM_SIZE/WM_MOVE aren't recorded as user drags.
static APPLYING_DISPLAY_MODE: AtomicBool = AtomicBool::new(false);
static PENDING_SWAP_CHAIN_RESIZE: AtomicBool = AtomicBool::new(false);
static LOGGED_PRESENTER_FAILURE: AtomicBool = AtomicBool::new(false);

// Original user32 functions, captured from the game's IAT before we overwrite the slots.
static ORIGINAL_CREATE_WINDOW_EX_A: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_SCREEN_TO_CLIENT: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_CLIENT_TO_SCREEN: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_GET_WINDOW_RECT: AtomicUsize = AtomicUsize::new(0);

type CreateWindowExAFn = unsafe extern "system" fn(
    u32,
    *const u8,
    *const u8,
    u32,
    i32,
    i32,
    i32,
    i32,
    HWND,
    HMENU,
    HINSTANCE,
    *const c_void,
) -> HWND;
type ScreenToClientFn = unsafe extern "system" fn(HWND, *mut POINT) -> BOOL;
type ClientToScreenFn = unsafe extern "system" fn(HWND, *mut POINT) -> BOOL;
type GetWindowRectFn = unsafe extern "system" fn(HWND, *mut RECT) -> BOOL;

static HOOK_RENDER_CONFIGURATION: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static HOOK_IS_RESOLUTION_POSSIBLE: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static HOOK_APPLY_WINDOW_STYLE: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static HOOK_SHOW_FRAME: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());

// Locks a mutex and ignores poisoning (a panic inside a hook aborts the process anyway).
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    return mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
}

// Installs every patch and hook. Called at process entry, before S4_Main creates any window.
pub fn install_direct3d11_display_wrapper(
    launcher_settings: &LauncherSettings,
) -> Result<(), Box<dyn std::error::Error>> {
    let main_base = require_module(b"S4_Main.exe\0", "S4_Main.exe")?;
    let gfx_base = require_module(b"GfxEngine.dll\0", "GfxEngine.dll")?;

    init_window_state(launcher_settings);

    // Must happen before any window/monitor/D3D11 call
    if !enable_dpi_awareness() {
        println!(
            "[DLL] WARNING: Failed to set DPI awareness. This shouldn't happen unless you've set DPI manually in Windows Compatibility properties tab."
        );
    }

    disable_compatibility_checks(main_base, gfx_base)?;
    patch_win32_imports(main_base, gfx_base)?;

    // Replace S4's own window styler, which would otherwise reset the window on every menu <-> match change.
    install_return_hook(
        main_base + S4_MAIN_APPLY_RENDER_WINDOW_STYLE_AND_SIZE_FUNCTION,
        hook_apply_render_window_style_and_size,
        main_base,
        &HOOK_APPLY_WINDOW_STYLE,
    )?;

    // Replace IGfxEngine::ShowFrame to present through D3D11.
    install_return_hook_with_stack_cleanup(
        gfx_base + GFX_SHOW_FRAME_FUNCTION,
        4,
        show_frame_hook,
        gfx_base,
        &HOOK_SHOW_FRAME,
    )?;

    println!("[DX11Wrapper] Display wrapper hooks installed");
    return Ok(());
}

fn init_window_state(settings: &LauncherSettings) {
    let mut window = WindowState::new();
    window.mode = settings.window_mode;
    window.display = display_mode_for(settings.window_mode);

    // Fixed Windowed opens at the launcher resolution. Every other mode starts from the 800x600 menu size.
    if settings.window_mode == WindowMode::Windowed {
        window.client_size = (
            settings.resolution_width.max(640) as i32,
            settings.resolution_height.max(480) as i32,
        );
    }

    *lock(&WINDOW) = window;
}

fn enable_dpi_awareness() -> bool {
    let Ok(user32_dll) = (unsafe { LoadLibraryA(s!("user32.dll")) }) else {
        return false;
    };

    // Windows 10 1703+: per-monitor v2 (-4), falling back to per-monitor v1 (-3).
    type SetProcessDpiAwarenessContextFn = unsafe extern "system" fn(isize) -> i32;
    if let Some(symbol) = unsafe { GetProcAddress(user32_dll, s!("SetProcessDpiAwarenessContext")) }
    {
        let set_context: SetProcessDpiAwarenessContextFn = unsafe { transmute(symbol) };
        if unsafe { set_context(-4) } != 0 {
            println!("[DPI] Enabled PER_MONITOR_AWARE_V2 (-4)");
            return true;
        }
        if unsafe { set_context(-3) } != 0 {
            println!("[DPI] Enabled PER_MONITOR_AWARE (-3)");
            return true;
        }
        println!(
            "[DPI] SetProcessDpiAwarenessContext(-4/-3) returned 0 (already set or overridden)"
        );
    }

    // Older Windows.
    type SetProcessDpiAwareFn = unsafe extern "system" fn() -> i32;
    if let Some(symbol) = unsafe { GetProcAddress(user32_dll, s!("SetProcessDPIAware")) } {
        let set_aware: SetProcessDpiAwareFn = unsafe { transmute(symbol) };
        if unsafe { set_aware() } != 0 {
            println!("[DPI] Enabled legacy SetProcessDPIAware()");
            return true;
        }
    }

    return false;
}

// Overwrites one import slot of a module with hook_address. Returns false if the module doesn't import it.
// We patch the game's own IAT (never user32.dll itself) so D3D11, DXGI and Wine keep calling the real functions.
fn patch_iat_slot(
    module_base: usize,
    iat_rva: usize,
    hook_address: usize,
    original_storage: Option<&AtomicUsize>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let current = unsafe { *((module_base + iat_rva) as *const usize) };
    if current == 0 {
        return Ok(false);
    }
    if let Some(storage) = original_storage {
        storage.store(current, SeqCst);
    }
    write_text_section(
        module_base + iat_rva,
        &(hook_address as u32).to_le_bytes(),
        None,
    )?;
    return Ok(true);
}

fn patch_win32_imports(
    main_base: usize,
    gfx_base: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    patch_iat_slot(
        main_base,
        S4_MAIN_IMPORT_CREATE_WINDOW_EX_A_POINTER,
        hook_create_window_ex_a as *const () as usize,
        Some(&ORIGINAL_CREATE_WINDOW_EX_A),
    )?;

    let screen_to_client_hook = hook_screen_to_client as *const () as usize;
    if patch_iat_slot(
        main_base,
        S4_MAIN_IMPORT_SCREEN_TO_CLIENT_POINTER,
        screen_to_client_hook,
        Some(&ORIGINAL_SCREEN_TO_CLIENT),
    )? {
        patch_iat_slot(
            gfx_base,
            GFX_IMPORT_SCREEN_TO_CLIENT_POINTER,
            screen_to_client_hook,
            None,
        )?;
    }

    patch_iat_slot(
        main_base,
        S4_MAIN_IMPORT_CLIENT_TO_SCREEN_POINTER,
        hook_client_to_screen as *const () as usize,
        Some(&ORIGINAL_CLIENT_TO_SCREEN),
    )?;

    patch_iat_slot(
        main_base,
        S4_MAIN_IMPORT_GET_WINDOW_RECT_POINTER,
        hook_get_window_rect as *const () as usize,
        Some(&ORIGINAL_GET_WINDOW_RECT),
    )?;

    return Ok(());
}

// The game checks at boot whether it can claim a 16 bit exclusive primary surface, then takes over the whole display.
// That is impossible on modern desktops (32 bit surfaces, window managers and so on), so each of those checks is patched out
// individually. The globals are left alone on purpose, the game still has to think it owns a fullscreen primary
// surface so its normal render path runs. At the end of each frame its blit to the primary surface is replaced by
// our D3D11 presentation to our window (show_frame_hook).
fn disable_compatibility_checks(
    main_base: usize,
    gfx_base: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    // The game loads its fullscreen flag into bl. xor bl, bl makes it "windowed", which skips SetDisplayMode
    // and selects DDSCL_NORMAL.
    let force_windowed_flag = [0x30u8, 0xDB, 0x90, 0x90, 0x90, 0x90, 0x90]; // xor bl, bl + nops
    write_text_section(
        gfx_base + GFX_PROBE_HARDWARE_CAPABILITIES_FULLSCREEN_LOAD,
        &force_windowed_flag,
        Some(&[0x8A, 0x9C, 0x24, 0xA0, 0x02, 0x00, 0x00]),
    )?;
    write_text_section(
        gfx_base + GFX_PROBE_SOFTWARE_CAPABILITIES_FULLSCREEN_LOAD,
        &force_windowed_flag,
        Some(&[0x8A, 0x9C, 0x24, 0xA0, 0x01, 0x00, 0x00]),
    )?;

    // Allocate the 16bit surface in system RAM instead of VRAM (DDSCAPS_VIDEOMEMORY 0x4000 -> DDSCAPS_SYSTEMMEMORY 0x0800),
    // VRAM allocation often fails on modern systems for 16 bit surfaces.
    write_text_section(
        gfx_base + GFX_SURFACE_A_CREATE_MEMORY_POOL_IMMEDIATE,
        &[0x08],
        Some(&[0x40]),
    )?;

    // SetCooperativeLevel flags 0x11 (FULLSCREEN | EXCLUSIVE | ALLOWREBOOT) -> 0x08 (DDSCL_NORMAL).
    write_text_section(
        gfx_base + GFX_INITIALIZE_SOFTWARE_COOPERATIVE_LEVEL_IMMEDIATE,
        &[0x08],
        Some(&[0x11]),
    )?;

    // Skip IDirectDraw7::SetDisplayMode, we never change the desktop display mode.
    write_text_section(
        gfx_base + GFX_INITIALIZE_SOFTWARE_SKIP_SET_DISPLAY_MODE_JUMP,
        &[0xEB, 0x53],
        Some(&[0x74, 0x53]),
    )?;

    // Skip clearing the primary surface. In the original that cleared the exclusive screen, here it would clear the entire desktop.
    write_text_section(
        gfx_base + GFX_INITIALIZE_SOFTWARE_SKIP_CLEAR_PRIMARY_JUMP,
        &[0xEB, 0x0A],
        Some(&[0x74, 0x0A]),
    )?;

    // Skip the "Primary surface is not 16 bpp" check, which always fails on 32 bit desktops.
    write_text_section(
        gfx_base + GFX_INITIALIZE_SOFTWARE_SKIP_16BIT_CHECK_JUMP,
        &[0xEB, 0x19],
        Some(&[0x74, 0x19]),
    )?;

    // Skip restoring the fullscreen display mode when the GFX engine is rebuilt.
    write_text_section(
        gfx_base + GFX_DESTROY_BACKEND_SKIP_RESTORE_DISPLAY_MODE_JUMP,
        &[0xEB, 0x2B],
        Some(&[0x74, 0x2B]),
    )?;

    // Skip ShowWindow(SW_MINIMIZE) on focus loss, we are not exclusive fullscreen anymore.
    write_text_section(
        main_base + S4_MAIN_EVENT22_SKIP_MINIMIZE_JUMP,
        &[0xEB, 0x0F],
        Some(&[0x74, 0x0F]),
    )?;

    // Force the render config: software renderer + ForceBlit, so the game draws into an offscreen RAM surface
    // and blits it to the primary surface (which we intercept). The DX7 hardware path is not supported.
    install_return_hook(
        gfx_base + GFX_NORMALIZE_AND_LOG_RENDER_CONFIGURATION_FUNCTION,
        renderer_configuration_hook,
        0,
        &HOOK_RENDER_CONFIGURATION,
    )?;

    // The game rejects every resolution whose bit depth isn't 16, which is all of them now that SetDisplayMode is
    // skipped. Report every valid mode index as possible.
    install_return_hook_with_stack_cleanup(
        gfx_base + GFX_IS_RESOLUTION_POSSIBLE_FUNCTION,
        8,
        is_resolution_possible_hook,
        gfx_base,
        &HOOK_IS_RESOLUTION_POSSIBLE,
    )?;

    return Ok(());
}

struct Placement {
    style: WINDOW_STYLE,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

// Returns (full monitor rect, work area without taskbars) of the monitor the window is on.
// With an invalid handle (window not created yet) the primary monitor is used.
fn query_monitor_bounds(window_handle: HWND) -> (RECT, RECT) {
    let monitor = if window_handle.is_invalid() {
        unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
    } else {
        unsafe { MonitorFromWindow(window_handle, MONITOR_DEFAULTTONEAREST) }
    };

    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoA(monitor, &mut info) }.as_bool() {
        return (info.rcMonitor, info.rcWork);
    }

    let fallback = RECT {
        left: 0,
        top: 0,
        right: 1920,
        bottom: 1080,
    };
    return (fallback, fallback);
}

// Style and bounds for display:
// * Borderles: WS_POPUP over the whole monitor.
// * Windowed: framed (resizable only in Auto), at saved_rect if given, else client_size centered in the work area.
fn compute_placement(
    window_handle: HWND,
    mode: WindowMode,
    display: DisplayMode,
    client_size: (i32, i32),
    saved_rect: Option<RECT>,
) -> Placement {
    let (monitor, work_area) = query_monitor_bounds(window_handle);

    if display == DisplayMode::Borderless {
        return Placement {
            style: STYLE_BORDERLESS,
            x: monitor.left,
            y: monitor.top,
            width: (monitor.right - monitor.left).max(MIN_WINDOW_WIDTH),
            height: (monitor.bottom - monitor.top).max(MIN_WINDOW_HEIGHT),
        };
    }

    let style = if mode == WindowMode::Windowed {
        STYLE_WINDOWED_FIXED
    } else {
        STYLE_WINDOWED_RESIZABLE
    };

    if let Some(rect) = saved_rect {
        return Placement {
            style,
            x: rect.left,
            y: rect.top,
            width: (rect.right - rect.left).max(MIN_WINDOW_WIDTH),
            height: (rect.bottom - rect.top).max(MIN_WINDOW_HEIGHT),
        };
    }

    // save_rect is None, we have no clue where the window was (probably it's the first frame), so just center it

    // Grow the client size by the title bar and borders so they don't eat into the game image, then center it.
    let mut outer = RECT {
        left: 0,
        top: 0,
        right: client_size.0,
        bottom: client_size.1,
    };
    let _ = unsafe { AdjustWindowRectEx(&mut outer, style, false, Default::default()) };

    let work_width = (work_area.right - work_area.left).max(MIN_WINDOW_WIDTH);
    let work_height = (work_area.bottom - work_area.top).max(MIN_WINDOW_HEIGHT);
    let width = (outer.right - outer.left).min(work_width);
    let height = (outer.bottom - outer.top).min(work_height);
    return Placement {
        style,
        x: work_area.left + (work_width - width) / 2,
        y: work_area.top + (work_height - height) / 2,
        width,
        height,
    };
}

// Attaches subclassed_window_procedure once, keeping the game's own WndProc for forwarding.
fn ensure_subclassed(window_handle: HWND) {
    if window_handle.is_invalid() {
        return;
    }

    let handle_value = window_handle.0 as usize;
    let previous_handle = GAME_WINDOW.swap(handle_value, SeqCst);
    if previous_handle == handle_value && ORIGINAL_WNDPROC.load(SeqCst) != 0 {
        return;
    }

    let hook_address = subclassed_window_procedure as *const () as usize;
    let previous_proc =
        unsafe { SetWindowLongA(window_handle, GWL_WNDPROC, hook_address as i32) } as usize;
    // Never store ourselves as the original, that would make CallWindowProcA loop forever.
    if previous_proc != 0 && previous_proc != hook_address {
        ORIGINAL_WNDPROC.store(previous_proc, SeqCst);
    }
}

fn is_game_window(window_handle: HWND) -> bool {
    return !window_handle.is_invalid() && window_handle.0 as usize == GAME_WINDOW.load(SeqCst);
}

// Remembers where the framed window currently is (skipped while minimized, Windows reports (-32000, -32000)).
fn snapshot_windowed_rect(window_handle: HWND) {
    if unsafe { IsIconic(window_handle) }.as_bool() {
        return;
    }

    let mut rect = RECT::default();
    if unsafe { GetWindowRect(window_handle, &mut rect) }.is_ok() {
        lock(&WINDOW).saved_rect = Some(rect);
    }
}

// Called for user driven WM_SIZE / WM_MOVE: keeps saved_rect current while the window is framed.
fn track_windowed_rect(window_handle: HWND) {
    let display = lock(&WINDOW).display;
    if APPLYING_DISPLAY_MODE.load(SeqCst) || display != DisplayMode::Windowed {
        return;
    }
    snapshot_windowed_rect(window_handle);
}

// Restyles, resizes and shows the window for target.
fn apply_display_mode(window_handle: HWND, target: DisplayMode) {
    if window_handle.is_invalid() {
        return;
    }

    let previous = lock(&WINDOW).display;
    if previous == DisplayMode::Windowed && target == DisplayMode::Borderless {
        snapshot_windowed_rect(window_handle);
    }

    let (mode, client_size, saved_rect) = {
        let mut window = lock(&WINDOW);
        window.display = target;
        (window.mode, window.client_size, window.saved_rect)
    };
    PENDING_SWAP_CHAIN_RESIZE.store(true, SeqCst);

    let placement = compute_placement(window_handle, mode, target, client_size, saved_rect);

    // SetWindowPos sends WM_SIZE / WM_MOVE synchronously, the flag keeps them from being saved as user changes.
    APPLYING_DISPLAY_MODE.store(true, SeqCst);
    unsafe {
        SetWindowLongA(
            window_handle,
            GWL_STYLE,
            (placement.style.0 | WS_VISIBLE.0) as i32,
        );
        let _ = SetWindowPos(
            window_handle,
            None,
            placement.x,
            placement.y,
            placement.width,
            placement.height,
            SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
        let _ = ShowWindow(window_handle, SW_SHOW);
    }
    APPLYING_DISPLAY_MODE.store(false, SeqCst);
}

// Called every frame with the game's current render size. Does real work only when that size changes.
fn on_render_resolution_changed(window_handle: HWND, width: u32, height: u32) {
    if window_handle.is_invalid() || width == 0 || height == 0 {
        return;
    }

    let mode = {
        let mut window = lock(&WINDOW);
        if window.last_render_size == (width, height) {
            return;
        }
        window.last_render_size = (width, height);
        window.mode
    };

    match mode {
        WindowMode::Borderless | WindowMode::Windowed => {
            // Fixed modes: the window gets its final style and size once, then is never touched again.
            let already_revealed = replace(&mut lock(&WINDOW).revealed, true);
            if !already_revealed {
                apply_display_mode(window_handle, display_mode_for(mode));
            }
        }
        WindowMode::Auto => {
            // The window follows the game: framed at the render size, or borderless if the render size fills the monitor.
            let (monitor, _) = query_monitor_bounds(window_handle);
            let fills_monitor = width as i32 >= monitor.right - monitor.left
                && height as i32 >= monitor.bottom - monitor.top;
            {
                let mut window = lock(&WINDOW);
                window.client_size = (width as i32, height as i32);
                window.saved_rect = None; // A new render size always resets the framed bounds.
            }
            apply_display_mode(
                window_handle,
                if fills_monitor {
                    DisplayMode::Borderless
                } else {
                    DisplayMode::Windowed
                },
            );
        }
    }
}

// F11 / Alt+Enter. Only Auto may toggle, fixed modes stay as configured. Returns true if the key was consumed.
fn toggle_display_mode(window_handle: HWND) -> bool {
    let (mode, display) = {
        let window = lock(&WINDOW);
        (window.mode, window.display)
    };
    if mode != WindowMode::Auto {
        return false;
    }

    apply_display_mode(
        window_handle,
        if display == DisplayMode::Windowed {
            DisplayMode::Borderless
        } else {
            DisplayMode::Windowed
        },
    );
    return true;
}

// CreateWindowExA hook. The S4 window is created with its final style and bounds right away, because both DWM
// and wine cache the window type at creation and glitch if the style changes later.
// WS_VISIBLE is left out: S4 hides the window right after creation anyway, and apply_display_mode shows it
// once the render size is known.
unsafe extern "system" fn hook_create_window_ex_a(
    ex_style: u32,
    class_name: *const u8,
    window_name: *const u8,
    mut style: u32,
    mut x: i32,
    mut y: i32,
    mut width: i32,
    mut height: i32,
    parent: HWND,
    menu: HMENU,
    instance: HINSTANCE,
    param: *const c_void,
) -> HWND {
    let real_create_window: CreateWindowExAFn =
        unsafe { transmute(ORIGINAL_CREATE_WINDOW_EX_A.load(SeqCst)) };

    // A class_name <= 0xFFFF is an ATOM, not a string. Never dereference it.
    let is_main_window = (class_name as usize) > 0xFFFF
        && unsafe { CStr::from_ptr(class_name.cast()) }.to_bytes() == b"S4";
    if is_main_window {
        let (mode, client_size) = {
            let window = lock(&WINDOW);
            (window.mode, window.client_size)
        };
        let placement = compute_placement(
            HWND::default(),
            mode,
            display_mode_for(mode),
            client_size,
            None,
        );
        (style, x, y, width, height) = (
            placement.style.0,
            placement.x,
            placement.y,
            placement.width,
            placement.height,
        );
    }

    return unsafe {
        real_create_window(
            ex_style,
            class_name,
            window_name,
            style,
            x,
            y,
            width,
            height,
            parent,
            menu,
            instance,
            param,
        )
    };
}

// Replaces S4_ApplyRenderWindowStyleAndSize completely (the original is never called). Its only remaining job is
// publishing the game's internal render resolution.
unsafe extern "cdecl" fn hook_apply_render_window_style_and_size(
    _registers: *mut Registers,
    _original: usize,
    main_base: usize,
) -> usize {
    let window_handle = unsafe { *((main_base + S4_MAIN_WINDOW_HANDLE) as *const HWND) };
    ensure_subclassed(window_handle);

    // Byte +2 of the render config header is nonzero in GUI only mode (800x600 menu).
    let is_gui_only =
        unsafe { *((main_base + S4_MAIN_RENDER_CONFIG_HEADER + 2) as *const u8) } != 0;
    let (width, height) = if is_gui_only {
        (MENU_WIDTH as u32, MENU_HEIGHT as u32)
    } else {
        let mode_index =
            unsafe { *((main_base + S4_MAIN_RENDER_CONFIG_RESOLUTION_MODE) as *const u32) }.min(4)
                as usize;
        let table = main_base + S4_MAIN_RESOLUTION_TABLE;
        let w = unsafe { *((table + mode_index * 8) as *const u32) };
        let h = unsafe { *((table + mode_index * 8 + 4) as *const u32) };
        (w.max(1), h.max(1))
    };

    // Publish before returning so GuiEngine2 lays out its widgets for the right size.
    lock(&GEOMETRY).internal_size = (width as i32, height as i32);
    on_render_resolution_changed(window_handle, width, height);
    return 1;
}

fn call_original_wndproc(
    window_handle: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let original = ORIGINAL_WNDPROC.load(SeqCst);
    if original == 0 {
        return LRESULT(0);
    }

    let original_proc: WNDPROC = Some(unsafe { transmute(original) });
    return unsafe { CallWindowProcA(original_proc, window_handle, message, wparam, lparam) };
}

// Sits in front of the game's EventEngine_MainWindowProc.
unsafe extern "system" fn subclassed_window_procedure(
    window_handle: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_SIZE => {
            if wparam.0 != SIZE_MINIMIZED {
                PENDING_SWAP_CHAIN_RESIZE.store(true, SeqCst);
                track_windowed_rect(window_handle);
            }
            // The game must not see this: its EventEngine would rebuild the DirectDraw backend while the user drags.
            return unsafe { DefWindowProcA(window_handle, message, wparam, lparam) };
        }
        WM_MOVE => {
            track_windowed_rect(window_handle);
            return unsafe { DefWindowProcA(window_handle, message, wparam, lparam) };
        }
        WM_SYSKEYDOWN => {
            let alt_is_down = (lparam.0 as u32 & 0x2000_0000) != 0;
            if wparam.0 == VK_RETURN && alt_is_down && toggle_display_mode(window_handle) {
                return LRESULT(0);
            }
        }
        WM_KEYDOWN => {
            let is_auto_repeat = (lparam.0 & 0x4000_0000) != 0;
            if wparam.0 == VK_F11 && !is_auto_repeat && toggle_display_mode(window_handle) {
                return LRESULT(0);
            }
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN
        | WM_RBUTTONUP | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONUP => {
            let (client_x, client_y) = unpack_lparam_coordinates(lparam);
            let (game_x, game_y) = lock(&GEOMETRY).client_to_internal(client_x, client_y);
            return call_original_wndproc(
                window_handle,
                message,
                wparam,
                pack_lparam_coordinates(game_x, game_y),
            );
        }
        WM_MOUSEWHEEL => {
            // Unlike the other mouse messages the wheel carries screen coordinates.
            let (screen_x, screen_y) = unpack_lparam_coordinates(lparam);
            let mut point = POINT {
                x: screen_x,
                y: screen_y,
            };
            unscaled_screen_to_client(window_handle, &mut point);
            let (game_x, game_y) = lock(&GEOMETRY).client_to_internal(point.x, point.y);
            return call_original_wndproc(
                window_handle,
                message,
                wparam,
                pack_lparam_coordinates(game_x, game_y),
            );
        }
        _ => {}
    }

    return call_original_wndproc(window_handle, message, wparam, lparam);
}

fn pack_lparam_coordinates(x: i32, y: i32) -> LPARAM {
    let low = (x as i16 as u16) as usize;
    let high = ((y as i16 as u16) as usize) << 16;
    return LPARAM((high | low) as isize);
}

fn unpack_lparam_coordinates(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 as u32 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
    return (x, y);
}

// The real ScreenToClient, without our coordinate scaling.
fn unscaled_screen_to_client(window_handle: HWND, point: &mut POINT) {
    let original = ORIGINAL_SCREEN_TO_CLIENT.load(SeqCst);
    if original != 0 {
        let real_fn: ScreenToClientFn = unsafe { transmute(original) };
        let _ = unsafe { real_fn(window_handle, point) };
    } else {
        let _ = unsafe { ScreenToClient(window_handle, point) };
    }
}

unsafe extern "system" fn hook_screen_to_client(window_handle: HWND, point: *mut POINT) -> BOOL {
    let real_fn: ScreenToClientFn = unsafe { transmute(ORIGINAL_SCREEN_TO_CLIENT.load(SeqCst)) };

    let ok = unsafe { real_fn(window_handle, point) };
    if ok.as_bool() && !point.is_null() && is_game_window(window_handle) {
        let point = unsafe { &mut *point };
        (point.x, point.y) = lock(&GEOMETRY).client_to_internal(point.x, point.y);
    }
    return ok;
}

unsafe extern "system" fn hook_client_to_screen(window_handle: HWND, point: *mut POINT) -> BOOL {
    let real_fn: ClientToScreenFn = unsafe { transmute(ORIGINAL_CLIENT_TO_SCREEN.load(SeqCst)) };

    if !point.is_null() && is_game_window(window_handle) {
        let point = unsafe { &mut *point };
        // (0, 0) is the GUI asking for the window origin and stays as is. Anything else is a cursor warp (camera drag).
        if point.x != 0 || point.y != 0 {
            (point.x, point.y) = lock(&GEOMETRY).internal_to_client_and_remember(point.x, point.y);
        }
    }
    return unsafe { real_fn(window_handle, point) };
}

unsafe extern "system" fn hook_get_window_rect(window_handle: HWND, rectangle: *mut RECT) -> BOOL {
    let real_fn: GetWindowRectFn = unsafe { transmute(ORIGINAL_GET_WINDOW_RECT.load(SeqCst)) };

    let ok = unsafe { real_fn(window_handle, rectangle) };
    if ok.as_bool() && !rectangle.is_null() && is_game_window(window_handle) {
        let (width, height) = lock(&GEOMETRY).internal_size;
        if width > 0 && height > 0 {
            unsafe {
                *rectangle = RECT {
                    left: 0,
                    top: 0,
                    right: width,
                    bottom: height,
                }
            };
        }
    }
    return ok;
}

unsafe extern "cdecl" fn renderer_configuration_hook(
    registers: *mut Registers,
    original_address: usize,
    _user_data: usize,
) -> usize {
    type NormalizeConfigFn = unsafe extern "cdecl" fn(*mut u8) -> u8;
    let original_fn: NormalizeConfigFn = unsafe { transmute(original_address) };

    let config_ptr = unsafe { (*registers).get_arg(1) } as *mut u8;
    if !config_ptr.is_null() {
        unsafe {
            // Byte +3 = 0: software renderer. Flag 0x20: ForceBlit (draw into an offscreen surface, then blit).
            *config_ptr.add(3) = 0;
            let flags = config_ptr.add(4) as *mut u32;
            *flags = (*flags & !0x03) | 0x20;
            ensure_subclassed(*(config_ptr.add(12) as *const HWND));
        }
    }

    return unsafe { original_fn(config_ptr) as usize };
}

unsafe extern "cdecl" fn is_resolution_possible_hook(
    registers: *mut Registers,
    _original_address: usize,
    gfx_base: usize,
) -> usize {
    let mode_index = unsafe { (*registers).get_arg(2) };
    let backend = unsafe { *((gfx_base + GFX_RENDER_BACKEND_POINTER) as *const *mut u8) };
    return if !backend.is_null() && mode_index <= 4 {
        1
    } else {
        0
    };
}

struct FrameSource {
    backend_ptr: *mut u8,
    surface: *mut c_void,
    width: u32,
    height: u32,
    is_rgb565: bool,
}

enum FrameSelection {
    // Nothing to show this frame. Report success to the game.
    Skip,
    // The backend is gone or has latched an error. Report failure to the game.
    Error,
    Frame(FrameSource),
}

// Figures out which of the game's surfaces holds the picture that should be on screen this frame.
fn select_frame_source(gfx_base: usize, engine_ptr: *const u8) -> FrameSelection {
    if unsafe { *((gfx_base + GFX_SUPPRESS_SHOW_FRAME_FLAG) as *const u32) } != 0 {
        return FrameSelection::Skip;
    }

    let backend_ptr = unsafe { *((gfx_base + GFX_RENDER_BACKEND_POINTER) as *const *mut u8) };
    if backend_ptr.is_null()
        || unsafe { *backend_ptr.add(GFX_RENDER_BACKEND_GUI_ERROR_LATCH_OFFSET) } != 0
    {
        return FrameSelection::Error;
    }

    let output_width = unsafe { *((gfx_base + GFX_OUTPUT_WIDTH) as *const u32) };
    let output_height = unsafe { *((gfx_base + GFX_OUTPUT_HEIGHT) as *const u32) };
    let config_flags = unsafe { *((gfx_base + GFX_ACTIVE_RENDER_CONFIGURATION + 4) as *const u32) };
    let is_video = !engine_ptr.is_null() && unsafe { *engine_ptr.add(20) } != 0;

    let (surface, width, height) = if is_video {
        // Videos are at most 640x480.
        let surface = unsafe {
            *(backend_ptr.add(GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET as usize)
                as *const *mut c_void)
        };
        (surface, output_width.min(640), output_height.min(480))
    } else if (config_flags & 0x40) != 0 {
        let surface = unsafe {
            *(backend_ptr.add(GFX_RENDER_BACKEND_GUI_SURFACES_OFFSET) as *const *mut c_void)
        };
        (surface, output_width, output_height)
    } else {
        let surface = unsafe {
            *(backend_ptr.add(GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET as usize)
                as *const *mut c_void)
        };
        (surface, output_width, output_height)
    };

    if surface.is_null() || width == 0 || height == 0 {
        return FrameSelection::Skip;
    }

    let is_rgb565 = unsafe { *((gfx_base + GFX_PIXEL_FORMAT_MODE) as *const u32) } == 2;
    return FrameSelection::Frame(FrameSource {
        backend_ptr,
        surface,
        width,
        height,
        is_rgb565,
    });
}

// Subclasses the window, follows render size changes, and checks that there is something to draw into.
// Returns false if the window is hidden or has no area.
fn prepare_window_for_frame(window_handle: HWND, width: u32, height: u32) -> bool {
    if window_handle.is_invalid() {
        return true;
    }

    ensure_subclassed(window_handle);
    on_render_resolution_changed(window_handle, width, height);

    let mut client = RECT::default();
    return unsafe { IsWindowVisible(window_handle).as_bool() }
        && unsafe { GetClientRect(window_handle, &mut client) }.is_ok()
        && client.right > client.left
        && client.bottom > client.top;
}

// Locks the game's 16 bit software surface. If it was lost (focus switch), restores it and retries once.
fn lock_ddraw_surface(surface: *mut c_void) -> Option<(u32, *mut u16)> {
    let mut pitch: u32 = 0;
    let mut pixels: *mut u16 = null_mut();
    if gfx_surface_lock(surface, &mut pitch, &mut pixels) != DDERR_SURFACELOST && !pixels.is_null()
    {
        return Some((pitch, pixels));
    }

    if gfx_surface_restore(surface) == 0
        && gfx_surface_lock(surface, &mut pitch, &mut pixels) != DDERR_SURFACELOST
        && !pixels.is_null()
    {
        return Some((pitch, pixels));
    }

    println!("Failed to lock the surface even after restoring!");
    return None;
}

// Resizes the swap chain if needed, publishes the new picture placement for mouse mapping, and draws the frame.
fn present_to_swap_chain(
    presenter: &mut Direct3D11Presenter,
    frame: &FrameSource,
    pitch: u32,
    pixels: *mut u16,
) -> bool {
    let force_resize = PENDING_SWAP_CHAIN_RESIZE.swap(false, SeqCst);
    if !unsafe { presenter.sync_swap_chain_size(force_resize) } {
        return false;
    }

    let (swap_chain_width, swap_chain_height) = presenter.swap_chain_dimensions();
    let viewport = compute_aspect_fitted_viewport(
        swap_chain_width as i32,
        swap_chain_height as i32,
        frame.width as i32,
        frame.height as i32,
    );
    lock(&GEOMETRY).publish_frame(viewport, (frame.width as i32, frame.height as i32));

    return unsafe {
        presenter.present_pixels(
            pixels,
            pitch,
            frame.width,
            frame.height,
            frame.is_rgb565,
            viewport,
        )
    };
}

// Largest rectangle with the source's aspect ratio that fits the client area, centered (black bars on the rest).
// Returns (left, top, width, height).
fn compute_aspect_fitted_viewport(
    client_width: i32,
    client_height: i32,
    source_width: i32,
    source_height: i32,
) -> (i32, i32, i32, i32) {
    if client_width <= 0 || client_height <= 0 || source_width <= 0 || source_height <= 0 {
        return (0, 0, client_width.max(1), client_height.max(1));
    }

    let client_wide = (client_width as i64) * (source_height as i64);
    let source_tall = (client_height as i64) * (source_width as i64);
    if client_wide > source_tall {
        // Client is wider than the source: bars left and right.
        let fitted_width = ((source_tall / source_height as i64) as i32).max(1);
        return (
            (client_width - fitted_width) / 2,
            0,
            fitted_width,
            client_height,
        );
    }

    // Client is taller than the source (or equal): bars top and bottom.
    let fitted_height = ((client_wide / source_width as i64) as i32).max(1);
    return (
        0,
        (client_height - fitted_height) / 2,
        client_width,
        fitted_height,
    );
}

// Replaces IGfxEngine::ShowFrame, takes the game's finished 16-bit frame and draws it with D3D11.
unsafe extern "cdecl" fn show_frame_hook(
    registers: *mut Registers,
    _original_address: usize,
    gfx_base: usize,
) -> usize {
    let engine_ptr = unsafe { (*registers).get_arg(1) as *const u8 };
    let window_handle = unsafe { *((gfx_base + GFX_CONFIGURED_WINDOW_HANDLE) as *const HWND) };

    if !window_handle.is_invalid() && unsafe { IsIconic(window_handle).as_bool() } {
        return 1;
    }

    let frame = match select_frame_source(gfx_base, engine_ptr) {
        FrameSelection::Skip => return 1,
        FrameSelection::Error => return 0,
        FrameSelection::Frame(frame) => frame,
    };

    if !prepare_window_for_frame(window_handle, frame.width, frame.height) {
        unsafe {
            *frame
                .backend_ptr
                .add(GFX_RENDER_BACKEND_GUI_COMPOSITED_LATCH_OFFSET) = 0
        };
        return 1;
    }

    let Some((pitch, pixels)) = lock_ddraw_surface(frame.surface) else {
        return 0;
    };

    {
        let mut presenter_slot = lock(&PRESENTER);

        // The D3D11 device is created lazily, once the window exists and is visible.
        if presenter_slot.is_none() && !window_handle.is_invalid() {
            *presenter_slot = unsafe { Direct3D11Presenter::create(window_handle) };
            if presenter_slot.is_none() && !LOGGED_PRESENTER_FAILURE.swap(true, SeqCst) {
                println!("[Direct3D11] Direct3D11Presenter::create returned None");
            }
        }

        if let Some(presenter) = presenter_slot.as_mut() {
            if !present_to_swap_chain(presenter, &frame, pitch, pixels) {
                println!(
                    "[Direct3D11] Frame presentation failed; dropping presenter so next frame will attempt recovery"
                );
                *presenter_slot = None;
            }
        }
    }

    gfx_surface_unlock(frame.surface);
    // Clear GfxEngine's per frame "GUI composited" latch so the next frame updates the GUI layers from the begining.
    unsafe {
        *frame
            .backend_ptr
            .add(GFX_RENDER_BACKEND_GUI_COMPOSITED_LATCH_OFFSET) = 0
    };
    return 1;
}
