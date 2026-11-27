#![cfg_attr(debug_assertions, allow(dead_code, unused_variables, unused_imports))]

mod utility;
use std::{ffi::c_void, ptr::null_mut, sync::atomic::{AtomicPtr, Ordering}};

use ilhook::x86::{CallbackOption, HookFlags, HookPoint, HookType, Hooker, Registers};
use utility::*;

static CAM_WINDOW_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());

#[inline]
unsafe fn get_raw_dd7_surface(surface_wrapper: *mut c_void) -> *mut c_void
{
    // Every Gfx_Surface wrapper has a virtual method at vtable + 0x44.
    // Find that method and use it to retrieve the raw IDirectDrawSurface7* com pointer
    type GetRawSurfaceFn = unsafe extern "thiscall" fn(*mut c_void) -> *mut c_void;

    let vtbl = unsafe { *(surface_wrapper as *const *const usize) };
    let method_addr = unsafe { *vtbl.byte_add(GFX_SURFACE_WRAPPER_GET_RAW_SURFACE_VTBL_OFFSET) };
    let get_raw: GetRawSurfaceFn = unsafe { std::mem::transmute(method_addr) };

    unsafe { get_raw(surface_wrapper) }
}

#[inline]
unsafe fn d3d7_set_render_target(d3d_device: *mut c_void, raw_dd_surface: *mut c_void) -> i32
{
    type SetRenderTargetFn = unsafe extern "stdcall" fn(*mut c_void, *mut c_void, u32) -> i32;

    // Set Render Target is at vtable + 0x20 inside IDirect3DDevice7 COM object
    let vtbl = unsafe { *(d3d_device as *const *const usize) };
    let method_addr = unsafe { *vtbl.byte_add(ID3DDEVICE7_SET_RENDER_TARGET_VTBL_OFFSET) };
    let set_rt: SetRenderTargetFn = unsafe { std::mem::transmute(method_addr) };

    unsafe { set_rt(d3d_device, raw_dd_surface, 0) }
}

unsafe extern "cdecl" fn hook_render_camera_window_landscape(regs: *mut Registers, original: usize, gfx_base: usize) -> usize
{
    type RenderCamWindowLandscapeFn = unsafe extern "cdecl" fn(i32, i32) -> u8;
    let orig_fn: RenderCamWindowLandscapeFn = unsafe { std::mem::transmute(original) };
    let regs_ref = unsafe { &*regs };
    let tile_x = unsafe { regs_ref.get_arg(1) } as i32;
    let tile_y = unsafe { regs_ref.get_arg(2) } as i32;

    // Is hardware rendering enabled?
    let config_flags = unsafe { *((gfx_base + GFX_ACTIVE_RENDER_CONFIG + 4) as *const u32) };
    // Is backed even initialized? (should always be true if hardware rendering enabled, but still check just to be sure)
    let backend = unsafe { *((gfx_base + GFX_RENDER_BACKEND_PTR) as *const *mut c_void) };

    if !backend.is_null() && (config_flags & 1) != 0
    {
        let hw_init_done = unsafe { *(backend as *const u8).add(GFX_RENDER_BACKEND_HW_INIT_DONE_OFFSET) };
        let d3d_device = unsafe { *(backend.byte_add(GFX_RENDER_BACKEND_D3D_LANDSCAPE_DEVICE_OFFSET) as *const *mut c_void) };

        // Surfaces are not stored as IDirectDrawSurface7*, they're stored as settlers 4 own wrapper objects Gfx_Surface
        let cache_surf_wrapper = unsafe { *(backend.byte_add(GFX_RENDER_BACKEND_LANDSCAPE_CACHE_SURFACE_OFFSET as usize) as *const *mut c_void) };
        let final_surf_wrapper = unsafe { *(backend.byte_add(GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET as usize) as *const *mut c_void) };

        if hw_init_done != 0 && !d3d_device.is_null() && !cache_surf_wrapper.is_null() && !final_surf_wrapper.is_null()
        {
            // Get IDirectDrawSurface7* out of the wrappers
            let landscape_raw = unsafe { get_raw_dd7_surface(cache_surf_wrapper) };
            let final_raw = unsafe { get_raw_dd7_surface(final_surf_wrapper) };

            if !landscape_raw.is_null() && !final_raw.is_null() && unsafe { d3d7_set_render_target(d3d_device, final_raw) } == 0
            {
                // calling d3d7_set_render_target reset the dimensions of the render target back to full viewport.
                // So we've got to change them back to the small panel window dimensions
                type SetHwViewportRectsFn = unsafe extern "thiscall" fn(*mut c_void, i32, i32, i32, i32);
                let set_vp: SetHwViewportRectsFn = unsafe { std::mem::transmute(gfx_base + GFX_SET_HARDWARE_VIEWPORT_RECTANGLES_FN) };
                let cam_x = unsafe { *((gfx_base + GFX_CAM_WINDOW_SCREEN_X) as *const i32) };
                let cam_y = unsafe { *((gfx_base + GFX_CAM_WINDOW_SCREEN_Y) as *const i32) };
                let cam_w = unsafe { *((gfx_base + GFX_CAM_WINDOW_WIDTH) as *const i32) };
                let cam_h = unsafe { *((gfx_base + GFX_CAM_WINDOW_HEIGHT) as *const i32) };
                unsafe { set_vp(backend, cam_x, cam_y, cam_w, cam_h) };

                let res = unsafe { orig_fn(tile_x, tile_y) };
                // Set the render target to the previous value to not fuck anything up
                unsafe { d3d7_set_render_target(d3d_device, landscape_raw) };
                // There's no need to reset the viewport here to the previous value since the main RenderFrame resets it right after this
                // call anyway
                return res as usize;
            }
        }
    }

    // If in software mode, skip all this stuff and call the original where surface swap is already handled from install_in_game_hd()
    unsafe { orig_fn(tile_x, tile_y) as usize }
}

pub fn install_in_game_hd() -> bool 
{
    let main_base = unsafe { GetModuleHandleA(b"S4_Main.exe\0".as_ptr()) } as usize;
    let gfx_base = unsafe { GetModuleHandleA(b"GfxEngine.dll\0".as_ptr()) } as usize;
    let gui_base = unsafe { GetModuleHandleA(b"GuiEngine2.dll\0".as_ptr()) } as usize;

    let width: u32 = 1920;
    let height: u32 = 1080;

    let width_bytes = width.to_le_bytes();
    let height_bytes = height.to_le_bytes();

    // The game supports 3 resolution modes which dictate what the left panel contains
    // 1. 800x600 // Only buildings
    // 2. 1024x768 // buildings + resources
    // 3. 1280x1024 // buildings + resources + mini view
    // Here I modify the immediates for mode 3 inside the GFX dll. This is what dictates the render size of the game,
    // but the 1280x1024 still shows up in the game
    let mut success: bool = write_text_section(gfx_base + GFX_MODE_3_WIDTH_IMMEDIATE, &width_bytes);
    success &= write_text_section(gfx_base + GFX_MODE_3_HEIGHT_IMMEDIATE, &height_bytes);

    // I also modify the sizes for mode 3 inside S4_Main exe. They don't seem to do much and it works without this
    // but better safe than sorry I guess. Just make the state consistent everywhere
    success &= write_text_section(main_base + S4_MAIN_MODE_3_WIDTH_TABLE_ENTRY, &width_bytes);
    success &= write_text_section(main_base + S4_MAIN_MODE_3_HEIGHT_TABLE_ENTRY, &height_bytes);

    // The game was made to work at completely hardcoded resolutions, so when extending from the biggest
    // possible one (1280x1024) the left panel will have a 56 pixel tall gap below it. To save the resources
    // the game decided not to render the game map itself below the panel, so the actual rendering starts at X=212
    // (that's the width of the panel). So now neither the panel nor the game itself is rendering into that gap
    // which means nothing even clears it. So now that this gap exists the easiest thing to do is to just
    // make the game render the map below the left panel to cover that gap.

    let zero_u32: u32 = 0;
    let zero_bytes = zero_u32.to_le_bytes();
    // Make GFX engine render the map starting from X=0 instead of X=212
    success &= write_text_section(gui_base + GUI_SET_WIDTH_OF_LEFT_GUI_BORDER_ARG, &zero_bytes);

    // Tell S4_Main.exe viewport left edge is 0 (enables mouse input at X < 210 in the bottom left gap)
    // It's fine for gameplay because the left panel is GUI and GUI swallows input events before they're passed
    // down to the gameplay loop
    success &= write_text_section(main_base + S4_MAIN_VIEWPORT_LEFT_EDGE_ARG, &zero_bytes);

    // Important: The game allocates 2 fullscreen surfaces, one for the landscape (persistent across frames, it's just a cache
    // that is shifted in place with DeltaScrollBlit every time camera moves) and the main one that gets presented 
    // for everything else (units, buildings, cursor etc). The landscape surface is copied onto the main surface every frame
    // and then the units, buildings and all that stuff is redrawn. BUT the authors of the game actually made a mistake,
    // and instead of drawing the small left bottom corner view into the MAIN surface, they draw it into the LANDSCAPE surface.
    // This bug was masked by the fact that in the original game the landscape rendering was from X=212 to screen width, which
    // made everything in that surface below X=212 (including the small view)to be excluded from DeltaScrollBlit.
    // But now we just set the rendering to start from X = 0, we made the DeltaScrollBlit copy whatever was on that small 
    // view to the main landscape surface! And because that small view is redrawn and copied onto the cache landscape
    // surface (while landscape is not being redrawn), it causes shadowing. (look at images/SmallViewShadowingBug.png)
    // The simplest fix of this bug is to just make the small view render to the main surface not the landscape one.

    // Change all references of pLandscapeCacheSurface (+0x38) to pFinalRenderSurface (+0x3C) inside Gfx_RenderCameraWindowLandscape
    let final_render_surface_offset = [GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET];
    success &= write_text_section(gfx_base + GFX_RENDER_CAMERA_WINDOW_IS_LOST_SURFACE_IMMEDIATE, &final_render_surface_offset);
    success &= write_text_section(gfx_base + GFX_RENDER_CAMERA_WINDOW_BLIT_SURFACE_IMMEDIATE, &final_render_surface_offset);
    success &= write_text_section(gfx_base + GFX_RENDER_CAMERA_WINDOW_LOCK_SURFACE_IMMEDIATE, &final_render_surface_offset);
    success &= write_text_section(gfx_base + GFX_RENDER_CAMERA_WINDOW_UNLOCK_SURFACE_IMMEDIATE, &final_render_surface_offset);

    // Since we no longer draw to the landscape cache, skip redundant +0x38 -> +0x3C PiP blit at 0x18C05940 (xor edi, edi; jmp short 0x18C0598A; nop)
    // We xor edi because that's where the result of the blit is stored, 0 means success
    let skip_pip_cache_to_final_blit = [0x33u8, 0xFF, 0xEB, 0x46, 0x90];
    success &= write_text_section(gfx_base + GFX_RENDER_CAMERA_WINDOW_BLIT_INSTRUCTION, &skip_pip_cache_to_final_blit);

    // In Hardware Landscape mode (LandscapeHardware = 1), the 4 SW byte patches above don't redirect D3D7 drawing.
    // Hook Gfx_RenderCameraWindowLandscape to switch pD3DLandscapeDevice's render target to +0x3C during PiP rendering.
    let cam_hook_result = unsafe
    {
        Hooker::new(
            gfx_base + GFX_RENDER_CAMERA_WINDOW_LANDSCAPE_FN,
            HookType::Retn(0, hook_render_camera_window_landscape),
            CallbackOption::None,
            gfx_base,
            HookFlags::empty(),
        )
        .hook()
    };
    match cam_hook_result
    {
        Ok(hook) =>
        {
            let old = CAM_WINDOW_HOOK.swap(Box::into_raw(Box::new(hook)), Ordering::SeqCst);
            if !old.is_null()
            {
                unsafe { drop(Box::from_raw(old)); }
            }
        }
        Err(_) =>
        {
            success = false;
        }
    }

    return success;
}

#[unsafe(no_mangle)]
#[allow(non_snake_case)]
pub unsafe extern "system" fn DllMain(_hinst_dll: HINSTANCE, fdw_reason: DWORD, _lpv_reserved: LPVOID) -> BOOL
{
    unsafe { AllocConsole(); }
    if fdw_reason == DLL_PROCESS_ATTACH
    {
        // Windows API has inverted return code for whatever reason :p. 0 means error otherwise success, who tf designed this shit
        return install_in_game_hd() as i32;
    }

    return 1;
}