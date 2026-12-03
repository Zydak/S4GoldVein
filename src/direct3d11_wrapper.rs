use crate::direct3d11_presenter::*;

use crate::utility::*;
use ilhook::x86::{HookPoint, Registers};
use std::
{
    ffi::c_void,
    ptr::null_mut,
    sync::
    {
        Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU64, AtomicUsize, Ordering},
    },
};
use windows::
{
    Win32::
    {
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{GetMonitorInfoA, MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, ScreenToClient},
        System::LibraryLoader::{GetProcAddress, LoadLibraryA},
        UI::WindowsAndMessaging::
        {
            AdjustWindowRectEx, CallWindowProcA, GetWindowRect, GWL_STYLE, GWL_WNDPROC, IsIconic,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SW_SHOW, SetWindowLongA, SetWindowPos,
            ShowWindow, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
            WM_MBUTTONUP, WM_MOUSEWHEEL, WM_MOUSEMOVE, WM_MOVE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SIZE,
            WM_SYSKEYDOWN, WNDPROC, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
        },
    },
    core::{BOOL, s},
};

const VIRTUAL_KEY_RETURN: usize = 0x0D;
const VIRTUAL_KEY_F11: usize = 0x7A;
const DEFAULT_WINDOWED_WIDTH: i32 = 800;
const DEFAULT_WINDOWED_HEIGHT: i32 = 600;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum DisplayMode
{
    Windowed = 0,
    Borderless = 1,
    Fullscreen = 2,
}

static RENDER_CONFIGURATION_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static IS_RESOLUTION_POSSIBLE_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static SHOW_FRAME_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static APPLY_WINDOW_STYLE_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());

static GAME_WINDOW_HANDLE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_WINDOW_PROCEDURE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_SCREEN_TO_CLIENT: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_CLIENT_TO_SCREEN: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_GET_WINDOW_RECT: AtomicUsize = AtomicUsize::new(0);
static IS_INTERNAL_WINDOW_CHANGE: AtomicBool = AtomicBool::new(false);

static ACTIVE_DISPLAY_MODE: AtomicUsize = AtomicUsize::new(DisplayMode::Windowed as usize);
static VIEWPORT_LEFT: AtomicI32 = AtomicI32::new(0);
static VIEWPORT_TOP: AtomicI32 = AtomicI32::new(0);
static VIEWPORT_WIDTH: AtomicI32 = AtomicI32::new(DEFAULT_WINDOWED_WIDTH);
static VIEWPORT_HEIGHT: AtomicI32 = AtomicI32::new(DEFAULT_WINDOWED_HEIGHT);
static INTERNAL_RENDER_WIDTH: AtomicI32 = AtomicI32::new(DEFAULT_WINDOWED_WIDTH);
static INTERNAL_RENDER_HEIGHT: AtomicI32 = AtomicI32::new(DEFAULT_WINDOWED_HEIGHT);
static LAST_WARPED_COORDINATE_PAIR: AtomicU64 = AtomicU64::new(0);

static RENDERER_STATE: Mutex<Option<Direct3D11Presenter>> = Mutex::new(None);
static SAVED_WINDOWED_RECTANGLE: Mutex<Option<RECT>> = Mutex::new(None);
static DESIRED_WINDOWED_WIDTH: AtomicI32 = AtomicI32::new(DEFAULT_WINDOWED_WIDTH);
static DESIRED_WINDOWED_HEIGHT: AtomicI32 = AtomicI32::new(DEFAULT_WINDOWED_HEIGHT);
static LAST_ADAPTED_RENDER_DIMENSIONS: AtomicU64 = AtomicU64::new(0);
static PENDING_SWAP_CHAIN_RESIZE: AtomicBool = AtomicBool::new(false);
static PENDING_FULLSCREEN_STATE: AtomicI32 = AtomicI32::new(-1);
static LOGGED_PRESENTER_FAILURE: AtomicBool = AtomicBool::new(false);

// Fits the game image inside the window without stretching it out of shape. If the window is wider than the game, we get
// black bars on the left and right. If it is taller, we get black bars on the top and bottom.
fn compute_aspect_fitted_viewport(client_width: i32, client_height: i32, source_width: i32, source_height: i32) -> (i32, i32, i32, i32)
{
    if client_width <= 0 || client_height <= 0 || source_width <= 0 || source_height <= 0
    {
        return (0, 0, client_width.max(1), client_height.max(1));
    }

    let client_wide_scaled = (client_width as i64) * (source_height as i64);
    let source_tall_scaled = (client_height as i64) * (source_width as i64);

    if client_wide_scaled > source_tall_scaled
    {
        // Window is wider than the game, so add pillarbox bars on the left and right.
        let fitted_width = ((source_tall_scaled / source_height as i64) as i32).max(1);
        let left = (client_width - fitted_width) / 2;
        return (left, 0, fitted_width, client_height);
    }

    // Window is taller than or matches the game, so add letterbox bars on the top and bottom.
    let fitted_height = ((client_wide_scaled / source_width as i64) as i32).max(1);
    let top = (client_height - fitted_height) / 2;
    return (0, top, client_width, fitted_height);
}

// Translates a mouse point from actual window client pixels back into the game's internal resolution (like 800x600 or 1920x1080).
// Also clamps inside the fitted viewport so clicking on black bars still hits the nearest edge cleanly.
fn scale_client_to_internal_coordinates(client_x: i32, client_y: i32) -> (i32, i32)
{
    let viewport_left = VIEWPORT_LEFT.load(Ordering::Relaxed);
    let viewport_top = VIEWPORT_TOP.load(Ordering::Relaxed);
    let viewport_width = VIEWPORT_WIDTH.load(Ordering::Relaxed);
    let viewport_height = VIEWPORT_HEIGHT.load(Ordering::Relaxed);
    let internal_width = INTERNAL_RENDER_WIDTH.load(Ordering::Relaxed);
    let internal_height = INTERNAL_RENDER_HEIGHT.load(Ordering::Relaxed);

    if viewport_width <= 0 || viewport_height <= 0 || internal_width <= 0 || internal_height <= 0
    {
        return (client_x, client_y);
    }

    // When dragging the camera with right click, the game warps the cursor back with ClientToScreen + SetCursorPos and reads
    // it right back with ScreenToClient. Under weird scale ratios rounding can drift by 1 pixel per frame and make the camera
    // creep on its own, so if the coordinate matches the exact point we just warped, hand back the exact unrounded internal spot.
    let warped_pair = LAST_WARPED_COORDINATE_PAIR.load(Ordering::Relaxed);
    if warped_pair != 0
    {
        let warped_client_x = (warped_pair & 0xFFFF) as u16 as i16 as i32;
        let warped_client_y = ((warped_pair >> 16) & 0xFFFF) as u16 as i16 as i32;
        if client_x == warped_client_x && client_y == warped_client_y
        {
            let warped_internal_x = ((warped_pair >> 32) & 0xFFFF) as u16 as i16 as i32;
            let warped_internal_y = ((warped_pair >> 48) & 0xFFFF) as u16 as i16 as i32;
            return (warped_internal_x.clamp(0, internal_width - 1), warped_internal_y.clamp(0, internal_height - 1));
        }
    }

    let relative_x = (client_x - viewport_left).clamp(0, viewport_width - 1) as i64;
    let relative_y = (client_y - viewport_top).clamp(0, viewport_height - 1) as i64;
    let scaled_x = ((relative_x * internal_width as i64 + (viewport_width as i64 / 2)) / viewport_width as i64) as i32;
    let scaled_y = ((relative_y * internal_height as i64 + (viewport_height as i64 / 2)) / viewport_height as i64) as i32;

    return (scaled_x.clamp(0, internal_width - 1), scaled_y.clamp(0, internal_height - 1));
}

// Opposite direction of scale_client_to_internal_coordinates, used when the game wants to warp the cursor in game space.
fn scale_internal_to_client_coordinates(internal_x: i32, internal_y: i32) -> (i32, i32)
{
    let viewport_left = VIEWPORT_LEFT.load(Ordering::Relaxed);
    let viewport_top = VIEWPORT_TOP.load(Ordering::Relaxed);
    let viewport_width = VIEWPORT_WIDTH.load(Ordering::Relaxed);
    let viewport_height = VIEWPORT_HEIGHT.load(Ordering::Relaxed);
    let internal_width = INTERNAL_RENDER_WIDTH.load(Ordering::Relaxed);
    let internal_height = INTERNAL_RENDER_HEIGHT.load(Ordering::Relaxed);

    if viewport_width <= 0 || viewport_height <= 0 || internal_width <= 0 || internal_height <= 0
    {
        return (internal_x, internal_y);
    }

    let clamped_x = internal_x.clamp(0, internal_width - 1) as i64;
    let clamped_y = internal_y.clamp(0, internal_height - 1) as i64;
    let scaled_x = viewport_left + ((clamped_x * viewport_width as i64 + (internal_width as i64 / 2)) / internal_width as i64) as i32;
    let scaled_y = viewport_top + ((clamped_y * viewport_height as i64 + (internal_height as i64 / 2)) / internal_height as i64) as i32;

    return (scaled_x, scaled_y);
}

fn pack_signed_coordinates(x: i32, y: i32) -> LPARAM
{
    let low_word = (x as i16 as u16) as usize;
    let high_word = ((y as i16 as u16) as usize) << 16;
    return LPARAM((high_word | low_word) as isize);
}

fn unpack_signed_coordinates(packed_lparam: LPARAM) -> (i32, i32)
{
    let low_word = (packed_lparam.0 as u32 & 0xFFFF) as i16 as i32;
    let high_word = ((packed_lparam.0 as u32 >> 16) & 0xFFFF) as i16 as i32;
    return (low_word, high_word);
}

fn get_active_display_mode() -> DisplayMode
{
    return match ACTIVE_DISPLAY_MODE.load(Ordering::Relaxed)
    {
        1 => DisplayMode::Borderless,
        2 => DisplayMode::Fullscreen,
        _ => DisplayMode::Windowed,
    };
}

fn query_monitor_rectangle(window_handle: HWND) -> RECT
{
    let monitor = unsafe { MonitorFromWindow(window_handle, MONITOR_DEFAULTTONEAREST) };
    let mut monitor_info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    if unsafe { GetMonitorInfoA(monitor, &mut monitor_info) }.as_bool()
    {
        return monitor_info.rcMonitor;
    }
    return RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
}

// Updates the actual Win32 window borders, position, and size for Windowed, Borderless, or Fullscreen.
// For windowed mode we use AdjustWindowRectEx so the inner client area matches the game resolution 1:1 instead of
// letting the titlebar and window borders steal pixels from the game.
fn apply_window_geometry(window_handle: HWND, mode: DisplayMode)
{
    if window_handle.is_invalid()
    {
        return;
    }

    IS_INTERNAL_WINDOW_CHANGE.store(true, Ordering::SeqCst);

    let monitor_rectangle = query_monitor_rectangle(window_handle);
    let monitor_width = (monitor_rectangle.right - monitor_rectangle.left).max(640);
    let monitor_height = (monitor_rectangle.bottom - monitor_rectangle.top).max(480);

    match mode
    {
        DisplayMode::Windowed =>
        {
            let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
            unsafe { SetWindowLongA(window_handle, GWL_STYLE, style.0 as i32) };

            let target = if let Ok(saved) = SAVED_WINDOWED_RECTANGLE.lock()
            {
                *saved
            }
            else
            {
                None
            };

            let (x, y, width, height) = if let Some(rectangle) = target
            {
                (
                    rectangle.left,
                    rectangle.top,
                    (rectangle.right - rectangle.left).max(640),
                    (rectangle.bottom - rectangle.top).max(480),
                )
            }
            else
            {
                let mut adjusted_rectangle = RECT
                {
                    left: 0,
                    top: 0,
                    right: DESIRED_WINDOWED_WIDTH.load(Ordering::Relaxed).max(320),
                    bottom: DESIRED_WINDOWED_HEIGHT.load(Ordering::Relaxed).max(240),
                };
                let _ = unsafe { AdjustWindowRectEx(&mut adjusted_rectangle, style, false, Default::default()) };
                let width = (adjusted_rectangle.right - adjusted_rectangle.left).min(monitor_width);
                let height = (adjusted_rectangle.bottom - adjusted_rectangle.top).min(monitor_height);
                let left = monitor_rectangle.left + (monitor_width - width) / 2;
                let top = monitor_rectangle.top + (monitor_height - height) / 2;
                (left, top, width, height)
            };

            unsafe
            {
                let _ = SetWindowPos(
                    window_handle,
                    None,
                    x,
                    y,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
                let _ = ShowWindow(window_handle, SW_SHOW);
            }
        }
        DisplayMode::Borderless | DisplayMode::Fullscreen =>
        {
            let style = WS_POPUP | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
            unsafe
            {
                SetWindowLongA(window_handle, GWL_STYLE, style.0 as i32);
                let _ = SetWindowPos(
                    window_handle,
                    None,
                    monitor_rectangle.left,
                    monitor_rectangle.top,
                    monitor_width,
                    monitor_height,
                    SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
                );
                let _ = ShowWindow(window_handle, SW_SHOW);
            }
        }
    }

    IS_INTERNAL_WINDOW_CHANGE.store(false, Ordering::SeqCst);
}

// Switches between Windowed, Borderless, and Fullscreen cleanly without freezing.
fn apply_display_mode_to_window(window_handle: HWND, mode: DisplayMode)
{
    if window_handle.is_invalid()
    {
        return;
    }

    let previous_mode = get_active_display_mode();
    if previous_mode == DisplayMode::Windowed && mode != DisplayMode::Windowed
    {
        let mut current_rectangle = RECT::default();
        if unsafe { GetWindowRect(window_handle, &mut current_rectangle) }.is_ok()
        {
            if let Ok(mut saved) = SAVED_WINDOWED_RECTANGLE.lock()
            {
                *saved = Some(current_rectangle);
            }
        }
    }

    ACTIVE_DISPLAY_MODE.store(mode as usize, Ordering::Relaxed);
    PENDING_FULLSCREEN_STATE.store(if mode == DisplayMode::Fullscreen { 1 } else { 0 }, Ordering::Release);
    PENDING_SWAP_CHAIN_RESIZE.store(true, Ordering::Release);

    // When leaving DXGI exclusive fullscreen, do NOT call SetWindowLongA or SetWindowPos right away. Wait until
    // SetFullscreenState(false) actually finishes inside show_frame_hook, otherwise synchronous WM_SIZE messages can
    // deadlock DXGI while it is still tearing down exclusive mode.
    if !(previous_mode == DisplayMode::Fullscreen && mode != DisplayMode::Fullscreen)
    {
        apply_window_geometry(window_handle, mode);
    }
}

// Automatically picks Windowed or Borderless whenever Settlers 4 changes its internal resolution (for example 800x600 menu
// vs 1920x1080 gameplay). Smaller resolutions spawn a centered 1:1 window, and anything filling the monitor goes Borderless.
fn adapt_window_to_render_resolution(window_handle: HWND, width: u32, height: u32)
{
    if window_handle.is_invalid() || width == 0 || height == 0
    {
        return;
    }

    let dimension_key = ((width as u64) << 32) | (height as u64);
    if LAST_ADAPTED_RENDER_DIMENSIONS.swap(dimension_key, Ordering::Relaxed) == dimension_key
    {
        return;
    }

    DESIRED_WINDOWED_WIDTH.store(width as i32, Ordering::Relaxed);
    DESIRED_WINDOWED_HEIGHT.store(height as i32, Ordering::Relaxed);
    if let Ok(mut saved) = SAVED_WINDOWED_RECTANGLE.lock()
    {
        *saved = None;
    }

    let monitor_rectangle = query_monitor_rectangle(window_handle);
    let monitor_width = (monitor_rectangle.right - monitor_rectangle.left).max(1);
    let monitor_height = (monitor_rectangle.bottom - monitor_rectangle.top).max(1);

    let target_mode = if width as i32 >= monitor_width && height as i32 >= monitor_height
    {
        DisplayMode::Borderless
    }
    else
    {
        DisplayMode::Windowed
    };

    apply_display_mode_to_window(window_handle, target_mode);
}

// Replaces the window procedure with our own so we catch resizes, hotkeys, and mouse messages before EventEngine sees them.
fn ensure_window_subclassed(window_handle: HWND)
{
    if window_handle.is_invalid()
    {
        return;
    }

    let handle_value = window_handle.0 as usize;
    let previous = GAME_WINDOW_HANDLE.swap(handle_value, Ordering::SeqCst);
    if previous == handle_value && ORIGINAL_WINDOW_PROCEDURE.load(Ordering::SeqCst) != 0
    {
        return;
    }

    let procedure_address = subclassed_window_procedure as *const () as usize;
    let previous_procedure = unsafe { SetWindowLongA(window_handle, GWL_WNDPROC, procedure_address as i32) };
    if previous_procedure != 0 && previous_procedure as usize != procedure_address
    {
        ORIGINAL_WINDOW_PROCEDURE.store(previous_procedure as usize, Ordering::SeqCst);
    }
}

unsafe extern "system" fn subclassed_window_procedure(window_handle: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT
{
    let original_procedure = ORIGINAL_WINDOW_PROCEDURE.load(Ordering::SeqCst);

    match message
    {
        WM_SIZE =>
        {
            PENDING_SWAP_CHAIN_RESIZE.store(true, Ordering::Release);
            if !IS_INTERNAL_WINDOW_CHANGE.load(Ordering::SeqCst) && get_active_display_mode() == DisplayMode::Windowed
            {
                let mut current_rectangle = RECT::default();
                if unsafe { GetWindowRect(window_handle, &mut current_rectangle) }.is_ok()
                {
                    if let Ok(mut saved) = SAVED_WINDOWED_RECTANGLE.lock()
                    {
                        *saved = Some(current_rectangle);
                    }
                }
            }
            // Swallow WM_SIZE so EventEngine never triggers Settlers 4's stock DirectDraw RebuildRenderEnvironment while dragging the window.
            return LRESULT(0);
        }
        WM_MOVE =>
        {
            if !IS_INTERNAL_WINDOW_CHANGE.load(Ordering::SeqCst) && get_active_display_mode() == DisplayMode::Windowed
            {
                let mut current_rectangle = RECT::default();
                if unsafe { GetWindowRect(window_handle, &mut current_rectangle) }.is_ok()
                {
                    if let Ok(mut saved) = SAVED_WINDOWED_RECTANGLE.lock()
                    {
                        *saved = Some(current_rectangle);
                    }
                }
            }
            return LRESULT(0);
        }
        WM_SYSKEYDOWN =>
        {
            let is_alt_down = (lparam.0 as u32 & 0x2000_0000) != 0;
            if wparam.0 == VIRTUAL_KEY_RETURN && is_alt_down
            {
                let next_mode = match get_active_display_mode()
                {
                    DisplayMode::Windowed => DisplayMode::Borderless,
                    DisplayMode::Borderless | DisplayMode::Fullscreen => DisplayMode::Windowed,
                };
                apply_display_mode_to_window(window_handle, next_mode);
                return LRESULT(0);
            }
        }
        WM_KEYDOWN =>
        {
            if wparam.0 == VIRTUAL_KEY_F11 && lparam.0 & 0x40000000 == 0
            {
                let next_mode = match get_active_display_mode()
                {
                    DisplayMode::Windowed => DisplayMode::Borderless,
                    DisplayMode::Borderless => DisplayMode::Fullscreen,
                    DisplayMode::Fullscreen => DisplayMode::Windowed,
                };
                apply_display_mode_to_window(window_handle, next_mode);
                return LRESULT(0);
            }
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK
        | WM_MBUTTONDOWN | WM_MBUTTONUP =>
        {
            let (client_x, client_y) = unpack_signed_coordinates(lparam);
            let (game_x, game_y) = scale_client_to_internal_coordinates(client_x, client_y);
            let scaled_lparam = pack_signed_coordinates(game_x, game_y);
            let original: WNDPROC = Some(unsafe { std::mem::transmute(original_procedure) });
            return unsafe { CallWindowProcA(original, window_handle, message, wparam, scaled_lparam) };
        }
        WM_MOUSEWHEEL =>
        {
            // Windows packs screen coordinates into WM_MOUSEWHEEL lParam, while GuiEngine2 expects unscaled client coordinates.
            // Convert using the real unhooked ScreenToClient first so we do not double scale anything.
            let (screen_x, screen_y) = unpack_signed_coordinates(lparam);
            let mut point = POINT { x: screen_x, y: screen_y };
            type RealScreenToClientFunction = unsafe extern "system" fn(HWND, *mut POINT) -> BOOL;
            let real_screen_to_client_address = ORIGINAL_SCREEN_TO_CLIENT.load(Ordering::SeqCst);
            if real_screen_to_client_address != 0
            {
                let real_screen_to_client: RealScreenToClientFunction = unsafe { std::mem::transmute(real_screen_to_client_address) };
                let _ = unsafe { real_screen_to_client(window_handle, &mut point) };
            }
            else
            {
                let _ = unsafe { ScreenToClient(window_handle, &mut point) };
            }
            let (game_x, game_y) = scale_client_to_internal_coordinates(point.x, point.y);
            let scaled_lparam = pack_signed_coordinates(game_x, game_y);
            let original: WNDPROC = Some(unsafe { std::mem::transmute(original_procedure) });
            return unsafe { CallWindowProcA(original, window_handle, message, wparam, scaled_lparam) };
        }
        _ => {}
    }

    if original_procedure != 0
    {
        let original: WNDPROC = Some(unsafe { std::mem::transmute(original_procedure) });
        return unsafe { CallWindowProcA(original, window_handle, message, wparam, lparam) };
    }
    return LRESULT(0);
}

// Game calls ScreenToClient directly when polling the cursor (like edge scrolling, box selection, and FixCursor), so translate
// those window coordinates into internal game space just like we do for window mouse messages.
unsafe extern "system" fn hook_screen_to_client(window_handle: HWND, point: *mut POINT) -> BOOL
{
    type RealScreenToClientFunction = unsafe extern "system" fn(HWND, *mut POINT) -> BOOL;
    let real_address = ORIGINAL_SCREEN_TO_CLIENT.load(Ordering::SeqCst);
    let real_screen_to_client: RealScreenToClientFunction = unsafe { std::mem::transmute(real_address) };

    let result = unsafe { real_screen_to_client(window_handle, point) };
    if result.as_bool() && !point.is_null() && window_handle.0 as usize == GAME_WINDOW_HANDLE.load(Ordering::Relaxed)
    {
        let client_point = unsafe { &mut *point };
        let (game_x, game_y) = scale_client_to_internal_coordinates(client_point.x, client_point.y);
        client_point.x = game_x;
        client_point.y = game_y;
    }
    return result;
}

// Game calls ClientToScreen right before SetCursorPos when you drag or zoom the camera. Scale non zero coordinates back up
// to real display pixels so the cursor lands in the right spot, while keeping (0, 0) untouched for GUI origin queries.
unsafe extern "system" fn hook_client_to_screen(window_handle: HWND, point: *mut POINT) -> BOOL
{
    type RealClientToScreenFunction = unsafe extern "system" fn(HWND, *mut POINT) -> BOOL;
    let real_address = ORIGINAL_CLIENT_TO_SCREEN.load(Ordering::SeqCst);
    let real_client_to_screen: RealClientToScreenFunction = unsafe { std::mem::transmute(real_address) };

    if !point.is_null() && window_handle.0 as usize == GAME_WINDOW_HANDLE.load(Ordering::Relaxed)
    {
        let client_point = unsafe { &mut *point };
        if client_point.x != 0 || client_point.y != 0
        {
            let internal_x = client_point.x;
            let internal_y = client_point.y;
            let (scaled_x, scaled_y) = scale_internal_to_client_coordinates(internal_x, internal_y);
            let packed_pair = (scaled_x as u16 as u64)
                | ((scaled_y as u16 as u64) << 16)
                | ((internal_x as u16 as u64) << 32)
                | ((internal_y as u16 as u64) << 48);
            LAST_WARPED_COORDINATE_PAIR.store(packed_pair.max(1), Ordering::Relaxed);
            client_point.x = scaled_x;
            client_point.y = scaled_y;
        }
    }

    return unsafe { real_client_to_screen(window_handle, point) };
}

// GuiEngine and Event 626 query GetWindowRect to lay out tooltips and the bottom log bar. If we give them our real centered
// desktop coordinates or window borders, tooltips and logs spawn in the wrong spot, so lie and hand back (0, 0, internal_w, internal_h).
unsafe extern "system" fn hook_get_window_rect(window_handle: HWND, rectangle_pointer: *mut RECT) -> BOOL
{
    type RealGetWindowRectFunction = unsafe extern "system" fn(HWND, *mut RECT) -> BOOL;
    let real_address = ORIGINAL_GET_WINDOW_RECT.load(Ordering::SeqCst);
    let real_get_window_rect: RealGetWindowRectFunction = unsafe { std::mem::transmute(real_address) };

    let result = unsafe { real_get_window_rect(window_handle, rectangle_pointer) };
    if result.as_bool() && !rectangle_pointer.is_null() && window_handle.0 as usize == GAME_WINDOW_HANDLE.load(Ordering::Relaxed)
    {
        let internal_width = INTERNAL_RENDER_WIDTH.load(Ordering::Relaxed);
        let internal_height = INTERNAL_RENDER_HEIGHT.load(Ordering::Relaxed);
        if internal_width > 0 && internal_height > 0
        {
            let rectangle = unsafe { &mut *rectangle_pointer };
            rectangle.left = 0;
            rectangle.top = 0;
            rectangle.right = internal_width;
            rectangle.bottom = internal_height;
        }
    }
    return result;
}

// Replaces Settlers 4's stock window styler so it stops forcing the window back to (0, 0) or hiding it in exclusive popup mode.
// Updates our internal resolution right away before S4_Main calls GetWindowRect and lays out the GUI.
unsafe extern "cdecl" fn hook_apply_render_window_style_and_size(_registers: *mut Registers, _original: usize, main_base: usize) -> usize
{
    let window_handle = unsafe { *((main_base + S4_MAIN_WINDOW_HANDLE) as *const HWND) };
    ensure_window_subclassed(window_handle);

    let is_gui_only = unsafe { *((main_base + S4_MAIN_RENDER_CONFIG_HEADER + 2) as *const u8) } != 0;
    let (target_width, target_height) = if is_gui_only
    {
        (800u32, 600u32)
    }
    else
    {
        let mode_index = unsafe { *((main_base + S4_MAIN_RENDER_CONFIG_RESOLUTION_MODE) as *const u32) }.min(4) as usize;
        let table_base = main_base + S4_MAIN_RESOLUTION_TABLE;
        let width = unsafe { *((table_base + mode_index * 8) as *const u32) };
        let height = unsafe { *((table_base + mode_index * 8 + 4) as *const u32) };
        (width.max(1), height.max(1))
    };

    INTERNAL_RENDER_WIDTH.store(target_width as i32, Ordering::Relaxed);
    INTERNAL_RENDER_HEIGHT.store(target_height as i32, Ordering::Relaxed);
    adapt_window_to_render_resolution(window_handle, target_width, target_height);
    return 1;
}

fn enable_dpi_awarness() -> bool
{
    let Ok(user32_dll) = (unsafe { LoadLibraryA(s!("user32.dll")) })
    else
    {
        return false;
    };

    type SetProcessDpiAwarenessContextFunction = unsafe extern "system" fn(isize) -> i32;
    if let Some(symbol) = unsafe { GetProcAddress(user32_dll, s!("SetProcessDpiAwarenessContext")) }
    {
        let function: SetProcessDpiAwarenessContextFunction = unsafe { std::mem::transmute(symbol) };
        if unsafe { function(-4) } != 0
        {
            println!("[DPI] Enabled PER_MONITOR_AWARE_V2 (-4)");
            return true;
        }
        if unsafe { function(-3) != 0 }
        {
            println!("[DPI] Enabled PER_MONITOR_AWARE (-3)");
            return true;
        }
        println!("[DPI] SetProcessDpiAwarenessContext(-4/-3) returned 0 (already set or overridden)");
    }

    // Windows Vista/7/8 fallback
    type SetProcessDPIAwareFunction = unsafe extern "system" fn() -> i32;
    if let Some(symbol) = unsafe { GetProcAddress(user32_dll, s!("SetProcessDPIAware"))}
    {
        let function: SetProcessDPIAwareFunction = unsafe { std::mem::transmute(symbol) };
        if unsafe { function() } != 0
        {
            println!("[DPI] Enabled legacy SetProcessDPIAware()");
            return true;
        }
    }

    return false;
}

unsafe extern "cdecl" fn renderer_configuration_hook(registers: *mut Registers, original_address: usize, _user_data: usize) -> usize
{
    type NormalizeConfigurationFunction = unsafe extern "cdecl" fn(*mut u8) -> u8;
    let original_function: NormalizeConfigurationFunction = unsafe { std::mem::transmute(original_address) };

    let registers_reference = unsafe { &(*registers) };
    let config_ptr = unsafe { registers_reference.get_arg(1) } as *mut u8;

    if !config_ptr.is_null()
    {
        unsafe
        {
            // Keep fullscreen flag = 1 so the game thinks it's still running fullscreen
            // Use standard DirectDraw7 software path (byte 3 = 0) and set ForceBlit bit 0x20 so DirectDraw never flips a primary chain.
            *config_ptr.add(3) = 0;
            let flags_pointer = config_ptr.add(4) as *mut u32;
            *flags_pointer = (*flags_pointer & !0x03) | 0x20;

            let window_handle = *(config_ptr.add(12) as *const HWND);
            ensure_window_subclassed(window_handle);
        }
    }

    return unsafe { original_function(config_ptr) as usize };
}

unsafe extern "cdecl" fn is_resolution_possible_hook(registers: *mut Registers, _original_address: usize, user_data: usize) -> usize
{
    let registers_reference = unsafe { &(*registers) };
    let mode_index = unsafe { registers_reference.get_arg(2) };

    // user data is gfx_base here
    let backend = unsafe { *((user_data + GFX_RENDER_BACKEND_POINTER) as *const *mut u8) };
    // If backend exists and resolution mode is below 5 just always return true
    if !backend.is_null() && mode_index <= 4
    {
        return 1;
    }

    return 0;
}

unsafe extern "cdecl" fn show_frame_hook(registers: *mut Registers, _original_address: usize, user_data: usize) -> usize
{
    let gfx_base = user_data;
    let registers_reference = unsafe { &(*registers) };

    let engine_ptr = unsafe { registers_reference.get_arg(1) as *const u8 };
    let window_handle = unsafe { *((gfx_base + GFX_CONFIGURED_WINDOW_HANDLE) as *const HWND) };

    if !window_handle.is_invalid() && unsafe { IsIconic(window_handle).as_bool() }
    {
        return 1;
    }

    let suppress_show_frame = unsafe { *((gfx_base + GFX_SUPPRESS_SHOW_FRAME_FLAG) as *const u32) };
    if suppress_show_frame != 0
    {
        return 1;
    }

    let backend_ptr = unsafe { *((gfx_base + GFX_RENDER_BACKEND_POINTER) as *const *mut u8) };
    if backend_ptr.is_null() || unsafe { *backend_ptr.add(GFX_RENDER_BACKEND_GUI_ERROR_LATCH_OFFSET) } != 0
    {
        return 0
    }

    let output_width = unsafe { *((gfx_base + GFX_OUTPUT_WIDTH) as *const u32) };
    let output_height = unsafe { *((gfx_base + GFX_OUTPUT_HEIGHT) as *const u32) };
    let config_flags = unsafe { *((gfx_base + GFX_ACTIVE_RENDER_CONFIGURATION + 4) as *const u32) };
    let is_video_mode = !engine_ptr.is_null() && unsafe { *engine_ptr.add(20) } != 0;

    // Video
    let (source_surface, present_width, present_height) = if is_video_mode
    {
        let final_surface = unsafe { *(backend_ptr.add(GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET as usize) as *const *mut c_void) };
        (final_surface, output_width.min(640), output_height.min(480))
    }
    // Gui
    else if (config_flags & 0x40) != 0
    {
        let gui_slot_zero = unsafe { *(backend_ptr.add(GFX_RENDER_BACKEND_GUI_SURFACES_OFFSET) as *const *mut c_void) };
        (gui_slot_zero, output_width, output_height)
    }
    // Everything else
    else
    {
        let final_surface = unsafe { *(backend_ptr.add(GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET as usize) as *const *mut c_void) };
        (final_surface, output_width, output_height)
    };

    if source_surface.is_null() || present_width == 0 || present_height == 0
    {
        return 1;
    }

    let mut pitch: u32 = 0;
    let mut pixels = null_mut();
    if gfx_surface_lock(source_surface, &mut pitch, &mut pixels) == DDERR_SURFACELOST || pixels.is_null()
    {
        if gfx_surface_restore(source_surface) != 0 ||
            gfx_surface_lock(source_surface, &mut pitch, &mut pixels) == DDERR_SURFACELOST ||
            pixels.is_null()
        {
            // Can't recover now :p
            println!("Failed to lock the surface even after restoring!");
            return 0;
        }
    }

    let is_rgb565 = unsafe { *((gfx_base + GFX_PIXEL_FORMAT_MODE) as *const u32) } == 2;
    if !window_handle.is_invalid()
    {
        // Do window adaptation before locking RENDERER_STATE since SetWindowPos fires WM_SIZE synchronously.
        ensure_window_subclassed(window_handle);
        adapt_window_to_render_resolution(window_handle, present_width, present_height);
    }

    let pending_fullscreen = PENDING_FULLSCREEN_STATE.swap(-1, Ordering::AcqRel);
    if pending_fullscreen >= 0 && !window_handle.is_invalid()
    {
        let fullscreen_enabled = pending_fullscreen != 0;
        if let Ok(mut guard) = RENDERER_STATE.lock()
        {
            if guard.is_none()
            {
                *guard = unsafe { Direct3D11Presenter::create(window_handle) };
            }
            if let Some(presenter) = guard.as_mut()
            {
                IS_INTERNAL_WINDOW_CHANGE.store(true, Ordering::SeqCst);
                let ok = unsafe { presenter.set_fullscreen_state(fullscreen_enabled) };
                IS_INTERNAL_WINDOW_CHANGE.store(false, Ordering::SeqCst);
                if fullscreen_enabled && !ok
                {
                    println!("[Direct3D11] SetFullscreenState(true) failed, falling back to Borderless");
                    ACTIVE_DISPLAY_MODE.store(DisplayMode::Borderless as usize, Ordering::Relaxed);
                }
                PENDING_SWAP_CHAIN_RESIZE.store(true, Ordering::Release);
            }
        }
        if !fullscreen_enabled
        {
            // Now that the lock is dropped and DXGI exited exclusive fullscreen, restore our Windowed or Borderless window geometry.
            apply_window_geometry(window_handle, get_active_display_mode());
        }
    }

    if let Ok(mut guard) = RENDERER_STATE.lock()
    {
        if guard.is_none() && !window_handle.is_invalid()
        {
            // Wait until the first presented frame to spin up DX11 so we never touch D3D11 or DXGI inside DllMain's loader lock.
            *guard = unsafe { Direct3D11Presenter::create(window_handle) };
            if guard.is_none() && !LOGGED_PRESENTER_FAILURE.swap(true, Ordering::Relaxed)
            {
                println!("[Direct3D11] Direct3D11Presenter::create returned None");
            }
            if guard.is_some() && get_active_display_mode() == DisplayMode::Fullscreen
            {
                PENDING_FULLSCREEN_STATE.store(1, Ordering::Release);
            }
        }

        if let Some(presenter) = guard.as_mut()
        {
            let force_resize = PENDING_SWAP_CHAIN_RESIZE.swap(false, Ordering::AcqRel);
            let mut presented = unsafe { presenter.sync_swap_chain_size(force_resize) };
            if presented
            {
                let (swap_chain_width, swap_chain_height) = presenter.swap_chain_dimensions();
                let viewport = compute_aspect_fitted_viewport(
                    swap_chain_width as i32,
                    swap_chain_height as i32,
                    present_width as i32,
                    present_height as i32,
                );

                VIEWPORT_LEFT.store(viewport.0, Ordering::Relaxed);
                VIEWPORT_TOP.store(viewport.1, Ordering::Relaxed);
                let previous_viewport_width = VIEWPORT_WIDTH.swap(viewport.2, Ordering::Relaxed);
                let previous_viewport_height = VIEWPORT_HEIGHT.swap(viewport.3, Ordering::Relaxed);
                let previous_internal_width = INTERNAL_RENDER_WIDTH.swap(present_width as i32, Ordering::Relaxed);
                let previous_internal_height = INTERNAL_RENDER_HEIGHT.swap(present_height as i32, Ordering::Relaxed);
                if previous_viewport_width != viewport.2
                    || previous_viewport_height != viewport.3
                    || previous_internal_width != present_width as i32
                    || previous_internal_height != present_height as i32
                {
                    LAST_WARPED_COORDINATE_PAIR.store(0, Ordering::Relaxed);
                }

                presented = unsafe { presenter.present_pixels(pixels, pitch, present_width, present_height, is_rgb565, viewport) };
            }
            if !presented
            {
                println!("[Direct3D11] Frame presentation failed; dropping presenter so next frame will attempt recovery");
                *guard = None;
            }
        }
    }

    gfx_surface_unlock(source_surface);
    unsafe { *backend_ptr.add(GFX_RENDER_BACKEND_GUI_COMPOSITED_LATCH_OFFSET) = 0 };
    return 1;
}

// The game has multiple compatibility checks and routines at boot. They check whether the game can claim 16bit primary surface
// and then set it's own properties over the entire display. That's pretty much impossible on modern desktops because we have window managers
// and bit depth is 32 bit, so all these checks and functions need to get disabled for the game to even boot up on modern PCs without
// any compatibility layers. It's important to patch only these specific checks and not the global values, the game still has to think
// that it exclusively owns the primary surface and is running fullscreen so the normal rendering path can happen. At the end of the frame
// the game tries to blit it's RAM direct draw surface onto the primary surface, this blit is intercepted in another hook switching the
// primary surface for our DX11 surface. We own that surface and the window fully which means we can run windowed mode and stretch that
// buffer however the fuck we want during that intercepted blit giving us full control over what gets presented on screen.
fn disable_compatibility_checks(main_base: usize, gfx_base: usize) -> Result<(), Box<dyn std::error::Error>>
{
    // Game loads fullscreen flag into bl, so just set bl to 0 which means windowed. This way it will skip the SetDisplayMode and
    // return DDSCL_NORMAL window mode
    let set_windowed_flag_bytes = [0x30u8, 0xDB, 0x90, 0x90, 0x90, 0x90, 0x90]; // xor bl, bl + nops
    write_text_section(gfx_base + GFX_PROBE_HARDWARE_CAPABILITIES_FULLSCREEN_LOAD, &set_windowed_flag_bytes, Some(&[0x8A, 0x9C, 0x24, 0xA0, 0x02, 0x00, 0x00]))?;
    write_text_section(gfx_base + GFX_PROBE_SOFTWARE_CAPABILITIES_FULLSCREEN_LOAD, &set_windowed_flag_bytes, Some(&[0x8A, 0x9C, 0x24, 0xA0, 0x01, 0x00, 0x00]))?;

    // Game tries to allocate the direct draw 16 bit surface in VRAM, which will often fail on modern systems because they use 32 bit
    // so change that surface to be allocated in RAM instead of VRAM. DDSCAPS_VIDEOMEMORY (0x4000) into DDSCAPS_SYSTEMMEMORY (0x0800)
    write_text_section(gfx_base + GFX_SURFACE_A_CREATE_MEMORY_POOL_IMMEDIATE, &[0x08], Some(&[0x40]))?;

    // Game calls IDirectDraw7::SetCooperativeLevel with flags 0x11 (DDSCL_FULLSCREEN | DDSCL_EXCLUSIVE | DDSCL_ALLOWREBOOT)
    // which tries to take exclusive ownership of the entire display, so change that to 0x08 (DDSCL_NORMAL) so it doesn't mess up the screen
    write_text_section(gfx_base + GFX_INITIALIZE_SOFTWARE_COOPERATIVE_LEVEL_IMMEDIATE, &[0x08], Some(&[0x11]))?;

    // Game calls IDirectDraw7::SetDisplayMode with it's own refresh rate and bpp, so just skip it, don't set that stuff
    // since the game is no longer exclusively owning the entire display
    write_text_section(gfx_base + GFX_INITIALIZE_SOFTWARE_SKIP_SET_DISPLAY_MODE_JUMP, &[0xEB, 0x53], Some(&[0x74, 0x53]))?;

    // After creating its surface the game calls clear on the primary surface (which is our display). That's okay in the original
    // since the game set DDSCL_EXCLUSIVE, but here it's just a window so it would clear the entire desktop screen. Just skip that
    write_text_section(gfx_base + GFX_INITIALIZE_SOFTWARE_SKIP_CLEAR_PRIMARY_JUMP, &[0xEB, 0x0A], Some(&[0x74, 0x0A]))?;

    // Game checks whether the primary surface (display) is 16 bit, which is always false on modern displays which are 32 bit.
    // If that check fails the game aborts with "Primary surface is not 16 bpp", so just skip that check
    write_text_section(gfx_base + GFX_INITIALIZE_SOFTWARE_SKIP_16BIT_CHECK_JUMP, &[0xEB, 0x19], Some(&[0x74, 0x19]))?;
    
    // When the game rebuilds the GFX engine it tries to restore the display mode to fullscreen. So also skip that
    write_text_section(gfx_base + GFX_DESTROY_BACKEND_SKIP_RESTORE_DISPLAY_MODE_JUMP, &[0xEB, 0x2B], Some(&[0x74, 0x2B]))?;

    // When the game loses focus on the display, it calls ShowWindow(hwnd, SW_MINIMIZE), but since it may not be fullscreen
    // don't minimize the game on focus loss, just skip that call
    write_text_section(main_base + S4_MAIN_EVENT22_SKIP_MINIMIZE_JUMP, &[0xEB, 0x0F], Some(&[0x74, 0x0F]))?;

    // Gfx_NormalizeAndLogRenderConfiguration reads and sets parameters of the renderer, we care about ForceBlit
    // which dictates whether to draw directly to the primary surface and flip it or write to an offscreen one and then blit it
    // into the primary surface. ForceBlit has to be forced here so it never draws to primary surface, we intercept that blit to the primary
    // surface later on, switching it to OUR DX11 surface, so nothing is drawn directly into the primary surface. We also care about the
    // hardware vs software bits which dictate whether to use hardware DX7 or software renderer, software renderer has to be forced here
    // because there's no support for hardware renderer for now and there prolly won't be in the future. DX7 was deprecated ages ago
    // and I do not know how to get this shit running on win11. I think it's faster to run software than wrap this shit around with
    // dgVoodoo or something. If perf ever becomes a problem I'll see to that :p
    install_return_hook(
        gfx_base + GFX_NORMALIZE_AND_LOG_RENDER_CONFIGURATION_FUNCTION,
        renderer_configuration_hook,
        0,
        &RENDER_CONFIGURATION_HOOK
    )?;

    // Game checks which resolution is possible, on non matching resolutions it returns 0. But non matching resolution
    // also includes incorrect pixel bit depth, which on modern desktops is 32 while the game wants 16. This makes every
    // resolution technically impossible unless the game calls IDirectDraw7::SetDisplayMode setting the bit depth of the surface to 16,
    // but we just disabled that call, so this hook just makes sure that all resolutions return 1 (possible).
    install_return_hook_with_stack_cleanup(
        gfx_base + GFX_IS_RESOLUTION_POSSIBLE_FUNCTION,
        8,
        is_resolution_possible_hook,
        gfx_base,
        &IS_RESOLUTION_POSSIBLE_HOOK
    )?;

    return Ok(());
}

pub fn install_direct3d11_display_wrapper(launcher_settings: &LauncherSettings) -> Result<(), Box<dyn std::error::Error>>
{
    let main_base = require_module(b"S4_Main.exe\0", "S4_Main.exe")?;
    let gfx_base = require_module(b"GfxEngine.dll\0", "GfxEngine.dll")?;

    if !enable_dpi_awarness()
    {
        println!("[DLL] WARNING: Failed to set DPI awareness. This shouldn't happen unless you've set DPI manually in Windows Compatibility properties tab.");
    }

    // Disable all compatibility checks and patch everything so that the game doesn't try to take exclusive ownership of the primary
    // display surface
    disable_compatibility_checks(main_base, gfx_base)?;

    // Overwrite ScreenToClient, ClientToScreen, and GetWindowRect pointers in the Import Address Table so every Win32 coordinate
    // check in S4_Main and GfxEngine lines up with our scaled viewport instead of raw desktop pixels.
    let current_screen_to_client = unsafe { *((main_base + S4_MAIN_IMPORT_SCREEN_TO_CLIENT_POINTER) as *const usize) };
    if current_screen_to_client != 0
    {
        ORIGINAL_SCREEN_TO_CLIENT.store(current_screen_to_client, Ordering::SeqCst);
        let hook_pointer_bytes = (hook_screen_to_client as *const () as usize as u32).to_le_bytes();
        write_text_section(main_base + S4_MAIN_IMPORT_SCREEN_TO_CLIENT_POINTER, &hook_pointer_bytes, None)?;
        write_text_section(gfx_base + GFX_IMPORT_SCREEN_TO_CLIENT_POINTER, &hook_pointer_bytes, None)?;
    }

    let current_client_to_screen = unsafe { *((main_base + S4_MAIN_IMPORT_CLIENT_TO_SCREEN_POINTER) as *const usize) };
    if current_client_to_screen != 0
    {
        ORIGINAL_CLIENT_TO_SCREEN.store(current_client_to_screen, Ordering::SeqCst);
        let hook_pointer_bytes = (hook_client_to_screen as *const () as usize as u32).to_le_bytes();
        write_text_section(main_base + S4_MAIN_IMPORT_CLIENT_TO_SCREEN_POINTER, &hook_pointer_bytes, None)?;
    }

    let current_get_window_rect = unsafe { *((main_base + S4_MAIN_IMPORT_GET_WINDOW_RECT_POINTER) as *const usize) };
    if current_get_window_rect != 0
    {
        ORIGINAL_GET_WINDOW_RECT.store(current_get_window_rect, Ordering::SeqCst);
        let hook_pointer_bytes = (hook_get_window_rect as *const () as usize as u32).to_le_bytes();
        write_text_section(main_base + S4_MAIN_IMPORT_GET_WINDOW_RECT_POINTER, &hook_pointer_bytes, None)?;
    }

    // Take over window styling and sizing before S4_Main asks GetWindowRect where to put dialogs and tooltips.
    install_return_hook(
        main_base + S4_MAIN_APPLY_RENDER_WINDOW_STYLE_AND_SIZE_FUNCTION,
        hook_apply_render_window_style_and_size,
        main_base,
        &APPLY_WINDOW_STYLE_HOOK,
    )?;

    // Hook the final present and swap the surface to our own
    install_return_hook_with_stack_cleanup(
        gfx_base + GFX_SHOW_FRAME_FUNCTION,
        4,
        show_frame_hook,
        gfx_base,
        &SHOW_FRAME_HOOK
    )?;

    println!("[DX11Wrapper] Display wrapper hooks installed");
    return Ok(());
}