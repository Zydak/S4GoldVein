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
        Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        System::LibraryLoader::{GetProcAddress, LoadLibraryA},
        UI::WindowsAndMessaging::
        {
            AdjustWindowRectEx, CallWindowProcA, GetClientRect, GetWindowRect, GWL_STYLE, GWL_WNDPROC, IsIconic,
            SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SW_SHOW, SetWindowLongA, SetWindowPos,
            ShowWindow, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
            WM_MBUTTONUP, WM_MOUSEWHEEL, WM_MOUSEMOVE, WM_MOVE, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SIZE,
            WM_SYSKEYDOWN, WNDPROC, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_OVERLAPPEDWINDOW, WS_POPUP, WS_VISIBLE,
        },
    },
    core::{BOOL, Interface, PCSTR, s},
};

static RENDER_CONFIGURATION_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static IS_RESOLUTION_POSSIBLE_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static SHOW_FRAME_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());

static RENDERER_STATE: Mutex<Option<Direct3D11Presenter>> = Mutex::new(None);
static LOGGED_PRESENTER_FAILURE: AtomicBool = AtomicBool::new(false);
static INITIAL_WINDOW_SHOWN: AtomicBool = AtomicBool::new(false);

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
        if unsafe { function(-4) } != 0 || unsafe { function(-3) != 0 }
        {
            return true;
        }
    }

    // Windows Vista/7/8 fallback
    type SetProcessDPIAwareFunction = unsafe extern "system" fn() -> i32;
    if let Some(symbol) = unsafe { GetProcAddress(user32_dll, s!("SetProcessDPIAware"))}
    {
        let function: SetProcessDPIAwareFunction = unsafe { std::mem::transmute(symbol) };
        if unsafe { function() } != 0
        {
            return true;
        }
    }

    return false;
}

unsafe extern "cdecl" fn renderer_configuration_hook(registers: *mut Registers, original_address: usize, user_data: usize) -> usize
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
        }
    }

    return unsafe { original_function(config_ptr) as usize };
}

unsafe extern "cdecl" fn is_resolution_possible_hook(registers: *mut Registers, original_address: usize, user_data: usize) -> usize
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

unsafe extern "cdecl" fn show_frame_hook(registers: *mut Registers, original_address: usize, user_data: usize) -> usize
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
    if !window_handle.is_invalid() && !INITIAL_WINDOW_SHOWN.swap(true, Ordering::Relaxed)
    {
        // WinMain calls ShowWindow(hwnd, SW_HIDE) when fullscreen=1, expecting DirectDraw exclusive mode to reveal it.
        // Because we run in DDSCL_NORMAL, explicitly show the window before creating the presenter.
        let _ = unsafe { ShowWindow(window_handle, SW_SHOW) };
    }

    if let Ok(mut guard) = RENDERER_STATE.lock()
    {
        if guard.is_none() && !window_handle.is_invalid()
        {
            *guard = unsafe { Direct3D11Presenter::create(window_handle) };
            if guard.is_none() && !LOGGED_PRESENTER_FAILURE.swap(true, Ordering::Relaxed)
            {
                println!("[Direct3D11] Direct3D11Presenter::create returned None");
            }
        }

        if let Some(presenter) = guard.as_mut()
        {
            let presented = unsafe { presenter.present_pixels(pixels, pitch, present_width, present_height, is_rgb565) };
            if !presented
            {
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
fn disable_compatibility_checks(main_base: usize, gfx_base: usize) -> bool
{
    // Game loads fullscreen flag into bl, so just set bl to 0 which means windowed. This way it will skip the SetDisplayMode and
    // return DDSCL_NORMAL window mode
    let set_windowed_flag_bytes = [0x30u8, 0xDB, 0x90, 0x90, 0x90, 0x90, 0x90]; // xor bl, bl + nops
    let mut success = write_text_section(gfx_base + GFX_PROBE_HARDWARE_CAPABILITIES_FULLSCREEN_LOAD, &set_windowed_flag_bytes);
    success &= write_text_section(gfx_base + GFX_PROBE_SOFTWARE_CAPABILITIES_FULLSCREEN_LOAD, &set_windowed_flag_bytes);

    // Game tries to allocate the direct draw 16 bit surface in VRAM, which will often fail on modern systems because they use 32 bit
    // so change that surface to be allocated in RAM instead of VRAM. DDSCAPS_VIDEOMEMORY (0x4000) into DDSCAPS_SYSTEMMEMORY (0x0800)
    success &= write_text_section(gfx_base + GFX_SURFACE_A_CREATE_MEMORY_POOL_IMMEDIATE, &[0x08]);

    // Game calls IDirectDraw7::SetCooperativeLevel with flags 0x11 (DDSCL_FULLSCREEN | DDSCL_EXCLUSIVE | DDSCL_ALLOWREBOOT)
    // which tries to take exclusive ownership of the entire display, so change that to 0x08 (DDSCL_NORMAL) so it doesn't mess up the screen
    success &= write_text_section(gfx_base + GFX_INITIALIZE_SOFTWARE_COOPERATIVE_LEVEL_IMMEDIATE, &[0x08]);

    // Game calls IDirectDraw7::SetDisplayMode with it's own refresh rate and bpp, so just skip it, don't set that stuff
    // since the game is no longer exclusively owning the entire display
    success &= write_text_section(gfx_base + GFX_INITIALIZE_SOFTWARE_SKIP_SET_DISPLAY_MODE_JUMP, &[0xEB, 0x53]);

    // After creating its surface the game calls clear on the primary surface (which is our display). That's okay in the original
    // since the game set DDSCL_EXCLUSIVE, but here it's just a window so it would clear the entire desktop screen. Just skip that
    success &= write_text_section(gfx_base + GFX_INITIALIZE_SOFTWARE_SKIP_CLEAR_PRIMARY_JUMP, &[0xEB, 0x0A]);

    // Game checks whether the primary surface (display) is 16 bit, which is always false on modern displays which are 32 bit.
    // If that check fails the game aborts with "Primary surface is not 16 bpp", so just skip that check
    success &= write_text_section(gfx_base + GFX_INITIALIZE_SOFTWARE_SKIP_16BIT_CHECK_JUMP, &[0xEB, 0x19]);
    
    // When the game rebuilds the GFX engine it tries to restore the display mode to fullscreen. So also skip that
    success &= write_text_section(gfx_base + GFX_DESTROY_BACKEND_SKIP_RESTORE_DISPLAY_MODE_JUMP, &[0xEB, 0x2B]);

    // When the game loses focus on the display, it calls ShowWindow(hwnd, SW_MINIMIZE), but since it may not be fullscreen
    // don't minimize the game on focus loss, just skip that call
    success &= write_text_section(main_base + S4_MAIN_EVENT22_SKIP_MINIMIZE_JUMP, &[0xEB, 0x0F]);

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
    );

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
    );

    return success;
}

pub fn install_direct3d11_display_wrapper() -> bool
{
    let main_base = unsafe { GetModuleHandleA(b"S4_Main.exe\0".as_ptr()) } as usize;
    let gfx_base = unsafe { GetModuleHandleA(b"GfxEngine.dll\0".as_ptr()) } as usize;
    let gui_base = unsafe { GetModuleHandleA(b"GuiEngine2.dll\0".as_ptr()) } as usize;

    if !enable_dpi_awarness()
    {
        println!("WARNING: Failed to set DPI awareness. This shouldn't happen unless you've set DPI manually in Windows Compatibility properties tab.");
    }

    // Disable all compatibility checks and patch everything so that the game doesn't try to take exclusive ownership of the primary
    // display surface
    disable_compatibility_checks(main_base, gfx_base);

    // Hook the final present and swap the surface to our own
    install_return_hook_with_stack_cleanup(
        gfx_base + GFX_SHOW_FRAME_FUNCTION,
        4,
        show_frame_hook,
        gfx_base,
        &SHOW_FRAME_HOOK
    );

    return true;
}