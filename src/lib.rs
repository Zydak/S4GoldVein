#![cfg_attr(debug_assertions, allow(dead_code, unused_variables, unused_imports))]

mod utility;
use std::{ptr::{null, null_mut}, sync::atomic::{AtomicPtr, AtomicUsize, Ordering::Relaxed}};

use ilhook::{HookError, x86::{HookFlags, HookPoint, HookType, Hooker, Registers}};
use utility::*;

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