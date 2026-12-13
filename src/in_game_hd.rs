use crate::utility::*;
use ilhook::x86::{HookPoint, Registers};
use std::{ffi::c_void, ptr::null_mut, sync::atomic::AtomicPtr};

static CAMERA_WINDOW_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());

unsafe extern "cdecl" fn hook_render_camera_window_landscape(
    registers: *mut Registers,
    original: usize,
    graphics_base: usize,
) -> usize {
    type RenderCameraWindowLandscapeFunction = unsafe extern "cdecl" fn(i32, i32) -> u8;
    let original_function: RenderCameraWindowLandscapeFunction =
        unsafe { std::mem::transmute(original) };
    let registers_reference = unsafe { &*registers };
    let tile_x = unsafe { registers_reference.get_arg(1) } as i32;
    let tile_y = unsafe { registers_reference.get_arg(2) } as i32;

    // Is hardware rendering enabled?
    let configuration_flags =
        unsafe { *((graphics_base + GFX_ACTIVE_RENDER_CONFIGURATION + 4) as *const u32) };
    // Is backend even initialized? (should always be true if hardware rendering is enabled, but still check just to be sure)
    let backend = unsafe { *((graphics_base + GFX_RENDER_BACKEND_POINTER) as *const *mut c_void) };

    if !backend.is_null() && (configuration_flags & 1) != 0 {
        let hardware_initialization_done = unsafe {
            *(backend as *const u8).add(GFX_RENDER_BACKEND_HARDWARE_INITIALIZATION_DONE_OFFSET)
        };
        let direct3d_device = unsafe {
            *(backend.byte_add(GFX_RENDER_BACKEND_DIRECT3D_LANDSCAPE_DEVICE_OFFSET)
                as *const *mut c_void)
        };

        // Surfaces are not stored as IDirectDrawSurface7*, they are stored as Settlers 4's own wrapper objects Gfx_Surface
        let cache_surface_wrapper = unsafe {
            *(backend.byte_add(GFX_RENDER_BACKEND_LANDSCAPE_CACHE_SURFACE_OFFSET as usize)
                as *const *mut c_void)
        };
        let final_surface_wrapper = unsafe {
            *(backend.byte_add(GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET as usize)
                as *const *mut c_void)
        };

        if hardware_initialization_done != 0
            && !direct3d_device.is_null()
            && !cache_surface_wrapper.is_null()
            && !final_surface_wrapper.is_null()
        {
            // Get IDirectDrawSurface7* out of the wrappers
            let landscape_raw = get_raw_directdraw7_surface(cache_surface_wrapper);
            let final_raw = get_raw_directdraw7_surface(final_surface_wrapper);

            if !landscape_raw.is_null()
                && !final_raw.is_null()
                && direct3d7_set_render_target(direct3d_device, final_raw) == 0
            {
                // Calling direct3d7_set_render_target resets the dimensions of the render target back to full viewport.
                // So we have got to change them back to the small camera window dimensions.
                type SetHardwareViewportRectanglesFunction =
                    unsafe extern "thiscall" fn(*mut c_void, i32, i32, i32, i32);
                let set_viewport: SetHardwareViewportRectanglesFunction = unsafe {
                    std::mem::transmute(
                        graphics_base + GFX_SET_HARDWARE_VIEWPORT_RECTANGLES_FUNCTION,
                    )
                };
                let camera_window_x =
                    unsafe { *((graphics_base + GFX_CAMERA_WINDOW_SCREEN_X) as *const i32) };
                let camera_window_y =
                    unsafe { *((graphics_base + GFX_CAMERA_WINDOW_SCREEN_Y) as *const i32) };
                let camera_window_width =
                    unsafe { *((graphics_base + GFX_CAMERA_WINDOW_WIDTH) as *const i32) };
                let camera_window_height =
                    unsafe { *((graphics_base + GFX_CAMERA_WINDOW_HEIGHT) as *const i32) };
                unsafe {
                    set_viewport(
                        backend,
                        camera_window_x,
                        camera_window_y,
                        camera_window_width,
                        camera_window_height,
                    )
                };

                let result = unsafe { original_function(tile_x, tile_y) };
                // Set the render target back to the previous surface so we do not break subsequent main-map frames
                direct3d7_set_render_target(direct3d_device, landscape_raw);
                // There is no need to reset the viewport here to the previous value since RenderFrame resets it right after this
                // call anyway
                return result as usize;
            }
        }
    }

    // If in software mode, skip all this stuff and call the original where surface swap is already handled from install_in_game_hd()
    unsafe { original_function(tile_x, tile_y) as usize }
}

pub fn install_in_game_hd(
    launcher_settings: &LauncherSettings,
) -> Result<(), Box<dyn std::error::Error>> {
    let main_base = require_module(b"S4_Main.exe\0", "S4_Main.exe")?;
    let gfx_base = require_module(b"GfxEngine.dll\0", "GfxEngine.dll")?;
    let gui_base = require_module(b"GuiEngine2.dll\0", "GuiEngine2.dll")?;

    let width: u32 = launcher_settings.resolution_width;
    let height: u32 = launcher_settings.resolution_height;
    println!(
        "[HD] Applying in-game HD patches (target={}x{}, center_zoom={})",
        width, height, launcher_settings.center_zoom
    );

    let width_bytes = width.to_le_bytes();
    let height_bytes = height.to_le_bytes();

    // The game supports 3 resolution modes which dictate what the left panel contains
    // 1. 800x600 // Only buildings
    // 2. 1024x768 // buildings + resources
    // 3. 1280x1024 // buildings + resources + mini view
    // Here I modify the immediates for mode 3 inside the graphics dynamic link library. This is what dictates the render size of the game,
    // but the 1280x1024 still shows up in the game
    write_text_section(
        gfx_base + GFX_MODE_3_WIDTH_IMMEDIATE,
        &width_bytes,
        Some(&[0x00, 0x05, 0x00, 0x00]),
    )?;
    write_text_section(
        gfx_base + GFX_MODE_3_HEIGHT_IMMEDIATE,
        &height_bytes,
        Some(&[0x00, 0x04, 0x00, 0x00]),
    )?;

    // Also modify the sizes for mode 3 inside S4_Main executable.

    write_text_section(
        main_base + S4_MAIN_MODE_3_WIDTH_TABLE_ENTRY,
        &width_bytes,
        Some(&[0x00, 0x05, 0x00, 0x00]),
    )?;
    write_text_section(
        main_base + S4_MAIN_MODE_3_HEIGHT_TABLE_ENTRY,
        &height_bytes,
        Some(&[0x00, 0x04, 0x00, 0x00]),
    )?;

    // Force in-game rendering to always use mode 3 (while keeping the main menu in mode 1 = 800x600).
    // Replaces mov ecx, dword_7B8D88 at 0x004EC2BE with mov ecx, 3; nop and changes the default ScreenMode push to 3.
    write_text_section(
        main_base + S4_MAIN_DEFAULT_SCREEN_MODE_PUSH_IMMEDIATE,
        &[0x03],
        Some(&[0x01]),
    )?;
    write_text_section(
        main_base + S4_MAIN_INIT_RENDER_ENV_SCREEN_MODE_LOAD,
        &[0xB9, 0x03, 0x00, 0x00, 0x00, 0x90],
        Some(&[0x8B, 0x0D, 0x88, 0x8D, 0x7B, 0x00]),
    )?;

    // Fix left-panel UI mode height thresholds in S4_Main (0x00561430) so intermediate heights don't clip panels:
    //   height <= 767  (e.g. 600..767): buildings only (UI mode 1)
    //   768..=1023     (e.g. 768, 900): buildings + resources (UI mode 2)
    //   height >= 1024 (e.g. 1024, 1080+): buildings + resources + mini camera view (UI mode 3)
    write_text_section(
        main_base + S4_MAIN_GUI_LAYOUT_RESOURCES_MIN_HEIGHT_IMMEDIATE,
        &767u32.to_le_bytes(),
        Some(&[0x58, 0x02, 0x00, 0x00]),
    )?;
    write_text_section(
        main_base + S4_MAIN_GUI_LAYOUT_CAMERA_WINDOW_MIN_HEIGHT_IMMEDIATE,
        &1023u32.to_le_bytes(),
        Some(&[0x00, 0x03, 0x00, 0x00]),
    )?;

    // The game was made to work at completely hardcoded resolutions, so when extending from the biggest
    // possible one (1280x1024) the left panel will have a 56 pixel tall gap below it. To save the resources
    // the game decided not to render the game map itself below the panel, so the actual rendering starts at X=212
    // (that's the width of the panel). So now neither the panel nor the game itself is rendering into that gap
    // which means nothing even clears it. So now that this gap exists the easiest thing to do is to just
    // make the game render the map below the left panel to cover that gap.

    let zero_u32: u32 = 0;
    let zero_bytes = zero_u32.to_le_bytes();
    // Make the graphics engine render the map starting from X=0 instead of X=212
    write_text_section(
        gui_base + GUI_SET_WIDTH_OF_LEFT_GUI_BORDER_ARGUMENT,
        &zero_bytes,
        Some(&[0xD4, 0x00, 0x00, 0x00]),
    )?;

    // Tell S4_Main.exe viewport left edge is 0 (enables mouse input at X < 210 in the bottom left gap)
    // It's fine for gameplay because the left panel is GUI and GUI swallows input events before they're passed
    // down to the gameplay loop
    write_text_section(
        main_base + S4_MAIN_VIEWPORT_LEFT_EDGE_ARGUMENT,
        &zero_bytes,
        Some(&[0xD2, 0x00, 0x00, 0x00]),
    )?;

    // Important: The game allocates 2 fullscreen surfaces, one for the landscape (persistent across frames, it's just a cache
    // that is shifted in place with DeltaScrollBlit every time camera moves) and the main one that gets presented
    // for everything else (units, buildings, cursor etc). The landscape surface is copied onto the main surface every frame
    // and then the units, buildings and all that stuff is redrawn. BUT the authors of the game actually made a mistake,
    // and instead of drawing the small left bottom corner view into the MAIN surface, they draw it into the LANDSCAPE surface.
    // This bug was masked by the fact that in the original game the landscape rendering was from X=212 to screen width, which
    // made everything in that surface below X=212 (including the small view) to be excluded from DeltaScrollBlit.
    // But now we just set the rendering to start from X = 0, we made the DeltaScrollBlit copy whatever was on that small
    // view to the main landscape surface! And because that small view is redrawn and copied onto the cache landscape
    // surface (while landscape is not being redrawn), it causes shadowing. (look at images/SmallViewShadowingBug.png)
    // The simplest fix of this bug is to just make the small view render to the main surface not the landscape one.

    // Change all references of landscapeCacheSurfacePointer (+0x38) to finalRenderSurfacePointer (+0x3C) inside Gfx_RenderCameraWindowLandscape
    let final_render_surface_offset = [GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET];
    let landscape_cache_surface_offset = [GFX_RENDER_BACKEND_LANDSCAPE_CACHE_SURFACE_OFFSET];
    write_text_section(
        gfx_base + GFX_RENDER_CAMERA_WINDOW_IS_LOST_SURFACE_IMMEDIATE,
        &final_render_surface_offset,
        Some(&landscape_cache_surface_offset),
    )?;
    write_text_section(
        gfx_base + GFX_RENDER_CAMERA_WINDOW_BLIT_SURFACE_IMMEDIATE,
        &final_render_surface_offset,
        Some(&landscape_cache_surface_offset),
    )?;
    write_text_section(
        gfx_base + GFX_RENDER_CAMERA_WINDOW_LOCK_SURFACE_IMMEDIATE,
        &final_render_surface_offset,
        Some(&landscape_cache_surface_offset),
    )?;
    write_text_section(
        gfx_base + GFX_RENDER_CAMERA_WINDOW_UNLOCK_SURFACE_IMMEDIATE,
        &final_render_surface_offset,
        Some(&landscape_cache_surface_offset),
    )?;

    // Since we no longer draw to the landscape cache, skip redundant +0x38 -> +0x3C small camera window blit at 0x18C05940 (xor edi, edi; jmp short 0x18C0598A; nop)
    // We xor edi because that's where the result of the blit is stored, 0 means success
    let skip_small_camera_cache_to_final_blit = [0x33u8, 0xFF, 0xEB, 0x46, 0x90];
    write_text_section(
        gfx_base + GFX_RENDER_CAMERA_WINDOW_BLIT_INSTRUCTION,
        &skip_small_camera_cache_to_final_blit,
        Some(&[0xA1, 0xF4, 0x64, 0xC6, 0x18]),
    )?;

    // In Hardware Landscape mode (LandscapeHardware = 1), the 4 software byte patches above don't redirect Direct3D7 drawing.
    // Hook Gfx_RenderCameraWindowLandscape to switch direct3DDevicePointer's render target to +0x3C during small camera window rendering.
    install_return_hook(
        gfx_base + GFX_RENDER_CAMERA_WINDOW_LANDSCAPE_FUNCTION,
        hook_render_camera_window_landscape,
        gfx_base,
        &CAMERA_WINDOW_HOOK,
    )?;

    if launcher_settings.center_zoom {
        // Also patch the zoom, originally in the game it zooms into width/3, change to width/2 since it looks nicer
        write_text_section(
            main_base + S4_MAIN_ZOOM_COORDINATES_INSTRUCTION,
            &[0x8B, 0xD7, 0xD1, 0xFA, 0x90, 0x90, 0x90],
            Some(&[0xB8, 0x56, 0x55, 0x55, 0x55, 0xF7, 0xEF]),
        )?;
    }

    println!("[HD] In-game HD patches applied successfully");
    return Ok(());
}
