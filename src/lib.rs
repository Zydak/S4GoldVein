#![cfg_attr(debug_assertions, allow(dead_code, unused_variables, unused_imports))]

mod utility;
use std::{ffi::c_void, ptr::null_mut, sync::{Mutex, atomic::{AtomicPtr, AtomicUsize, Ordering}}};

use ilhook::x86::{CallbackOption, HookFlags, HookPoint, HookType, Hooker, JmpToRetRoutine, Registers, RetnRoutine};
use utility::*;

static CAMERA_WINDOW_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static GUI_STIPPLE_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static GUI_CHECKER_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static GUI_COMPOSITE_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static GFX_BASE_ADDRESS: AtomicUsize = AtomicUsize::new(0);
static SHADOW_LOOKUP_TABLE_565_POINTER: AtomicPtr<u16> = AtomicPtr::new(null_mut());
static SHADOW_LOOKUP_TABLE_555_POINTER: AtomicPtr<u16> = AtomicPtr::new(null_mut());
static SOFTWARE_SHADOW_HOOKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

// Default opacity in hardware mode (~47% black -> keep 8/15 of the underlying pixel's brightness).
const SHADOW_DISCARD_PERCENTAGE: f32 = 7.0f32 / 15.0f32;

// Special transparency pixel value for GUI elements. When pixel has this value it will be semi transparent
// just like shadows
const GUI_TRANSPARENCY_KEY: u16 = 0x001E;

#[repr(C)]
struct GuiSurfaceDescription
{
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    use_color_key: u8,
    padding: [u8; 3],
}

// Because every Software surface pixel is a packed 16-bit RGB565/RGB555 integer, it is awkward to shade them
// in place, doing the bit unpacking and floating point math PER PIXEL PER FRAME is unnecessarily expensive,
// and since the game uses 16bit colors it can easily be precomputed into a 65,536 entry lookup table here.
fn build_shadow_lookup_table(is_rgb565: bool) -> *mut u16
{
    let mut table = vec![0u16; 65536];

    let red_mask   = if is_rgb565 { 0b1111100000000000 } else { 0b0111110000000000 };
    let green_mask = if is_rgb565 { 0b0000011111100000 } else { 0b0000001111100000 };
    let blue_mask  = 0b0000000000011111;

    let red_shift = if is_rgb565 { 11 } else { 10 };

    let shadow_keep_percentage = 1.0f32 - SHADOW_DISCARD_PERCENTAGE;

    for raw in 0..65536u32
    {
        let red = (raw & red_mask) >> red_shift;
        let green = (raw & green_mask) >> 5;
        let blue = raw & blue_mask;

        let darkened_red = (red as f32 * shadow_keep_percentage).round() as u32;
        let darkened_green = (green as f32 * shadow_keep_percentage).round() as u32;
        let darkened_blue = (blue as f32 * shadow_keep_percentage).round() as u32;

        table[raw as usize] = ((darkened_red << red_shift) | (darkened_green << 5) | darkened_blue) as u16;
    }

    return Box::into_raw(table.into_boxed_slice()) as *mut u16;
}

// g_Gfx_PixelFormatMode isn't initialized yet at DllMain time, so both modes are prebuilt
// RGB565 (mode 2) and RGB555 (mode 1) and picked at draw time instead.
#[inline]
fn active_shadow_lookup_table(graphics_base: usize) -> *const u16
{
    let pixel_format = unsafe { *((graphics_base + GFX_PIXEL_FORMAT_MODE) as *const u32) };
    let table_pointer = if pixel_format == 2
    {
        SHADOW_LOOKUP_TABLE_565_POINTER.load(Ordering::Relaxed)
    }
    else
    {
        SHADOW_LOOKUP_TABLE_555_POINTER.load(Ordering::Relaxed)
    };

    return table_pointer;
}

// S4 uses that if the shadow is fully on screen. All the zoom math runs once before this and all that's left to do is
// shade the pixel without any bounds checking
unsafe extern "cdecl" fn hook_software_shadow_unclipped(registers: *mut Registers, _original: usize, resume_address: usize) -> usize
{
    let registers_reference = unsafe { &mut *registers };
    let graphics_base = GFX_BASE_ADDRESS.load(Ordering::Relaxed);
    let lookup_table = active_shadow_lookup_table(graphics_base);
    let destination = registers_reference.edi as *mut u16;
    let count = registers_reference.edx as usize;

    for pixel_index in 0..count
    {
        let pixel_pointer = unsafe { destination.add(pixel_index) };
        unsafe { *pixel_pointer = *lookup_table.add(*pixel_pointer as usize) };
    }

    // EDI is a counter here, it has to advance to a position after the sprite after this call
    registers_reference.edi = unsafe { destination.add(count) } as u32;
    return resume_address;
}

// This is for shadows that are partially visible on screen (clipped). Bounds check for each pixel is needed here
unsafe extern "cdecl" fn hook_software_shadow_clipped(registers: *mut Registers, _original: usize, resume_address: usize) -> usize
{
    let registers_reference = unsafe { &mut *registers };
    let graphics_base = GFX_BASE_ADDRESS.load(Ordering::Relaxed);
    let lookup_table = active_shadow_lookup_table(graphics_base);

    let mut destination_address = registers_reference.edi as usize;
    let mut zoom_accumulator = registers_reference.ecx as i32;
    let texel_count = registers_reference.eax.saturating_sub(1);

    let zoom_step = unsafe { *((graphics_base + GFX_SHADOW_ZOOM_STEP) as *const i32) };
    let clip_left = unsafe { *((graphics_base + GFX_SHADOW_CLIP_LEFT) as *const usize) };
    let clip_right = unsafe { *((graphics_base + GFX_SHADOW_CLIP_RIGHT) as *const usize) };

    // Okay so this is super fucking confusing. The game runs with a software rasterizer, and I have no clue why
    // they didn't just use floats for this, maybe in 2001 they had no fpus or something I have no clue.
    // The code works like this:
    // zoom_step tells the renderer how much the game is zoomed in/out, 0x10000 means 100% zoom,
    // so 1 source texel = 1 screen pixel. zoom_accumulator (ecx) is a "pixel accumulator", simply put, how many pixels
    // we've accumulated, it starts negative at -0x10000, so if it's >=0 it means 1 pixel has been accumulated that's
    // ready to draw. So basically we're just advancing the accumulator until it reaches 1 and then draw that pixel,
    // otherwise it's skipped. So if the zoom is 0.5x (0x0800) we'll draw every second pixel from the source texels
    for _ in 0..texel_count
    {
        zoom_accumulator = zoom_accumulator.wrapping_add(zoom_step);
        while zoom_accumulator >= 0
        {
            // Draw only if on screen
            if destination_address >= clip_left && destination_address < clip_right
            {
                let pixel_pointer = destination_address as *mut u16;
                unsafe { *pixel_pointer = *lookup_table.add(*pixel_pointer as usize) };
            }
            destination_address += 2; // each pixel is 2 bytes (16 bits)
            zoom_accumulator -= 0x10000; // reset the accumulator
        }
    }

    registers_reference.edi = destination_address as u32;
    registers_reference.ecx = zoom_accumulator as u32;
    registers_reference.eax = 0;
    return resume_address;
}

// In software renderer the shadows are dithered black instead of being translucent. Unfortunately the code that did the
// dithering got inlined at 60+ sites inside 7 different draw sprite functions. So the easiest thing to do here is to just
// pattern match all these 60+ sites and change the shadow dithering to use transparency instead.
fn install_software_shadow_hooks(graphics_base: usize) -> bool
{
    GFX_BASE_ADDRESS.store(graphics_base, Ordering::Relaxed);

    if SHADOW_LOOKUP_TABLE_565_POINTER.load(Ordering::Relaxed).is_null()
    {
        SHADOW_LOOKUP_TABLE_565_POINTER.store(build_shadow_lookup_table(true), Ordering::Release);
    }
    if SHADOW_LOOKUP_TABLE_555_POINTER.load(Ordering::Relaxed).is_null()
    {
        SHADOW_LOOKUP_TABLE_555_POINTER.store(build_shadow_lookup_table(false), Ordering::Release);
    }

    let Some(text) = find_text_section(graphics_base)
    else
    {
        return false;
    };

    let text_start = text.as_ptr() as usize;
    let Ok(mut hooks) = SOFTWARE_SHADOW_HOOKS.lock()
    else
    {
        return false;
    };

    // Clipped pattern: test dword_18CB7E14, 1; jz +2; neg edx; dec eax; jz rel32
    // Note: The Windows Portable Executable loader may relocate the address in the test instruction
    // so build the 4 address bytes using live graphics_base instead of hardcoded address.
    let row_y_bytes = ((graphics_base + GFX_SHADOW_ROW_Y) as u32).to_le_bytes();
    let clipped_pattern = [
        0xF7u8, 0x05, row_y_bytes[0], row_y_bytes[1], row_y_bytes[2], row_y_bytes[3], 0x01, 0x00, 0x00, 0x00,
        0x74, 0x02, 0xF7, 0xDA, 0x48, 0x0F, 0x84
    ];

    // Unclipped pattern: and ebp, 2; and eax, 2; xor ebp, eax, then at +0x43 mov edi, ebp; xor eax, eax.
    let unclipped_pattern = [0x83u8, 0xE5, 0x02, 0x83, 0xE0, 0x02, 0x33, 0xE8];
    let unclipped_end = [0x8Bu8, 0xFD, 0x33, 0xC0];

    // Collect all sites before patching .text so we don't mutate memory while holding an immutable slice over it
    let mut clipped_sites: Vec<(usize, usize)> = Vec::new();
    let mut unclipped_sites: Vec<(usize, usize)> = Vec::new();

    let mut offset = 0usize;
    while offset + 21 <= text.len()
    {
        if text[offset..offset + 17] == clipped_pattern
        {
            let hook_address = text_start + offset;
            let relative_jump_offset = i32::from_le_bytes([text[offset + 17], text[offset + 18], text[offset + 19], text[offset + 20]]);
            let resume_address = (hook_address + 21).wrapping_add(relative_jump_offset as usize);
            clipped_sites.push((hook_address, resume_address));
            offset += 21;
            continue;
        }

        if offset + 0x47 <= text.len() && text[offset..offset + 8] == unclipped_pattern && text[offset + 0x43..offset + 0x47] == unclipped_end
        {
            let hook_address = text_start + offset;
            // Resume at +0x45 (xor eax, eax), skipping +0x43 (mov edi, ebp) since the hook already updated edi
            let resume_address = hook_address + 0x45;
            unclipped_sites.push((hook_address, resume_address));
            offset += 0x47;
            continue;
        }

        offset += 1;
    }

    if clipped_sites.is_empty() || unclipped_sites.is_empty()
    {
        return false;
    }

    for (hook_address, resume_address) in clipped_sites
    {
        if !install_jump_to_return_hook(hook_address, resume_address, hook_software_shadow_clipped, &mut hooks)
        {
            return false;
        }
    }

    for (hook_address, resume_address) in unclipped_sites
    {
        if !install_jump_to_return_hook(hook_address, resume_address, hook_software_shadow_unclipped, &mut hooks)
        {
            return false;
        }
    }

    return true;
}

// Composite our semi transparent pixels onto the finalRenderSurfacePointer (+0x3C):
// - color_key (0x001F): fully transparent, leave world pixel alone
// - GUI_TRANSPARENCY_KEY (0x001E): darken underlying world pixel smoothly using the shadow lookup table
// - anything else: opaque user-interface text/border/icon pixel
unsafe fn alpha_composite_gui_surface(
    final_surface: *mut c_void,
    gui_surface: *mut c_void,
    destination_rectangle: &GuiRectangle,
    source_rectangle: &GuiRectangle,
    color_key: u16,
    lookup_table: *const u16,
) -> bool
{
    let copy_width = (destination_rectangle.right - destination_rectangle.left).min(source_rectangle.right - source_rectangle.left);
    let copy_height = (destination_rectangle.bottom - destination_rectangle.top).min(source_rectangle.bottom - source_rectangle.top);
    if copy_width <= 0 || copy_height <= 0
    {
        return true;
    }

    let mut destination_pitch = 0u32;
    let mut destination_pixels: *mut u16 = null_mut();
    if gfx_surface_lock(final_surface, &mut destination_pitch, &mut destination_pixels) != 0 || destination_pixels.is_null()
    {
        return false;
    }

    let mut source_pitch = 0u32;
    let mut source_pixels: *mut u16 = null_mut();
    if gfx_surface_lock(gui_surface, &mut source_pitch, &mut source_pixels) != 0 || source_pixels.is_null()
    {
        gfx_surface_unlock(final_surface);
        return false;
    }

    for row in 0..copy_height
    {
        let source_row_pointer = unsafe { (source_pixels as *const u8).offset((source_rectangle.top + row) as isize * source_pitch as isize) as *const u16 };
        let destination_row_pointer = unsafe { (destination_pixels as *mut u8).offset((destination_rectangle.top + row) as isize * destination_pitch as isize) as *mut u16 };

        for column in 0..copy_width
        {
            let source_pixel = unsafe { *source_row_pointer.offset((source_rectangle.left + column) as isize) };
            if source_pixel == color_key
            {
                continue;
            }

            let destination_pixel_pointer = unsafe { destination_row_pointer.offset((destination_rectangle.left + column) as isize) };
            if source_pixel == GUI_TRANSPARENCY_KEY
            {
                unsafe { *destination_pixel_pointer = *lookup_table.add(*destination_pixel_pointer as usize) };
            }
            else
            {
                unsafe { *destination_pixel_pointer = source_pixel };
            }
        }
    }

    gfx_surface_unlock(gui_surface);
    gfx_surface_unlock(final_surface);
    return true;
}

#[inline]
unsafe fn read_gui_rectangle_arguments(registers: &Registers) -> (*mut u8, isize, i32, i32, i32, i32)
{
    let surface_pointer = unsafe { registers.get_arg(1) } as *mut u8;
    let pitch_bytes = unsafe { registers.get_arg(2) } as isize;
    let x = unsafe { registers.get_arg(3) } as i32;
    let y = unsafe { registers.get_arg(4) } as i32;
    let width = unsafe { registers.get_arg(5) } as i32;
    let height = unsafe { registers.get_arg(6) } as i32;

    return (surface_pointer, pitch_bytes, x, y, width, height);
}

#[inline]
unsafe fn fill_gui_rectangle_u16(surface_pointer: *mut u8, pitch_bytes: isize, x: i32, y: i32, width: i32, height: i32, color: u16)
{
    if surface_pointer.is_null() || width <= 0 || height <= 0
    {
        return;
    }

    for row in 0..height
    {
        let row_pointer = unsafe { surface_pointer.offset((y + row) as isize * pitch_bytes) as *mut u16 };
        for column in 0..width
        {
            unsafe { *row_pointer.offset((x + column) as isize) = color };
        }
    }
}

// Replaces GuiEngine_FillStippleRectangle16 (called for extended tooltips and initial translucent dialog backgrounds).
// Fills the offscreen rectangle solidly with GUI_TRANSPARENCY_KEY instead of alternating 0x0000 / 0x001F pixels.
unsafe extern "cdecl" fn hook_fill_stipple_rectangle_16(registers: *mut Registers, _original: usize, _user_data: usize) -> usize
{
    let (surface_pointer, pitch_bytes, x, y, width, height) = unsafe { read_gui_rectangle_arguments(&*registers) };
    unsafe { fill_gui_rectangle_u16(surface_pointer, pitch_bytes, x, y, width, height, GUI_TRANSPARENCY_KEY) };
    return 0;
}

// Replaces GuiEngine_FillCheckerRectangle16 when clearing with translucent control backgrounds ((0, 31) or (31, 0)).
// Every time a control inside a dialog (such as the message log bar) updates its text or buttons,
// GuiEngine_DrawControlPixels calls this to erase the old control area before redrawing, so without this hook
// every control update would paint a (0, 31) checkerboard right back on top of our sentinel background.
unsafe extern "cdecl" fn hook_fill_checker_rectangle_16(registers: *mut Registers, original: usize, _user_data: usize) -> usize
{
    type FillCheckerRectangleFunction = unsafe extern "cdecl" fn(*mut u8, isize, i32, i32, i32, i32, i32, i32) -> u64;

    let registers_reference = unsafe { &*registers };
    let (surface_pointer, pitch_bytes, x, y, width, height) = unsafe { read_gui_rectangle_arguments(registers_reference) };
    let color1 = (unsafe { registers_reference.get_arg(7) } & 0xFFFF) as u16;
    let color2 = (unsafe { registers_reference.get_arg(8) } & 0xFFFF) as u16;

    if (color1 == 0 && color2 == 31) || (color1 == 31 && color2 == 0)
    {
        unsafe { fill_gui_rectangle_u16(surface_pointer, pitch_bytes, x, y, width, height, GUI_TRANSPARENCY_KEY) };
        return 0;
    }

    let original_function: FillCheckerRectangleFunction = unsafe { std::mem::transmute(original) };
    return unsafe { original_function(surface_pointer, pitch_bytes, x, y, width, height, color1 as i32, color2 as i32) as usize };
}

// Replaces Gfx_CompositeVisibleGuiSurfaces for normal rendering ((configuration_flags & 0x40) == 0).
// Opaque panels (use_color_key == 0) still use the fast DirectDraw Blit, while the special semi transparent slots (!= 0)
// go through alpha_composite_gui_surface so our key pixels smoothly darken the live world underneath instead of dithering.
unsafe extern "cdecl" fn hook_composite_visible_gui_surfaces(_registers: *mut Registers, original: usize, graphics_base: usize) -> usize
{
    type CompositeGuiFunction = unsafe extern "cdecl" fn() -> u8;
    let original_function: CompositeGuiFunction = unsafe { std::mem::transmute(original) };

    // Bit 0x40 is fullscreen video playback mode for cutscenes, which composites slots 0/1 differently, so let the engine handle that path
    let configuration_flags = unsafe { *((graphics_base + GFX_ACTIVE_RENDER_CONFIGURATION + 4) as *const u32) };
    if (configuration_flags & 0x40) != 0
    {
        return unsafe { original_function() as usize };
    }

    let backend = unsafe { *((graphics_base + GFX_RENDER_BACKEND_POINTER) as *const *mut u8) };
    if backend.is_null()
    {
        return 1;
    }

    let final_surface = unsafe { *(backend.add(GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET as usize) as *const *mut c_void) };
    if final_surface.is_null()
    {
        return 1;
    }

    let output_width = unsafe { *((graphics_base + GFX_OUTPUT_WIDTH) as *const i32) };
    let output_height = unsafe { *((graphics_base + GFX_OUTPUT_HEIGHT) as *const i32) };
    let color_key_pointer = (graphics_base + GFX_GUI_SOURCE_COLOR_KEY_BLUE) as *const c_void;
    let color_key = (unsafe { *(color_key_pointer as *const u32) } & 0xFFFF) as u16;
    let lookup_table = active_shadow_lookup_table(graphics_base);

    let gui_surfaces = unsafe { backend.add(GFX_RENDER_BACKEND_GUI_SURFACES_OFFSET) as *const *mut c_void };
    let descriptions = (graphics_base + GFX_GUI_SURFACE_DESCRIPTIONS) as *const GuiSurfaceDescription;
    let visible_flags = (graphics_base + GFX_GUI_SURFACE_VISIBLE_FLAGS) as *const u8;
    let destination_rectangles = (graphics_base + GFX_GUI_CLIPPED_DESTINATION_RECTANGLES) as *const GuiRectangle;
    let source_rectangles = (graphics_base + GFX_GUI_CLIPPED_SOURCE_RECTANGLES) as *const GuiRectangle;

    for slot in 0..GFX_GUI_SURFACE_SLOT_COUNT
    {
        let gui_surface = unsafe { *gui_surfaces.add(slot) };
        let is_visible = unsafe { *visible_flags.add(slot) } != 0;
        let description = unsafe { &*descriptions.add(slot) };

        if gui_surface.is_null() || !is_visible || description.top >= output_height || description.left >= output_width
        {
            continue;
        }

        let destination_rectangle = unsafe { &*destination_rectangles.add(slot) };
        let source_rectangle = unsafe { &*source_rectangles.add(slot) };

        if description.use_color_key != 0
        {
            let composited = unsafe { alpha_composite_gui_surface(final_surface, gui_surface, destination_rectangle, source_rectangle, color_key, lookup_table) };
            if !composited
            {
                // Fall back to DirectDraw color key blit if Lock failed (such as surface lost) so Settlers 4 triggers its normal restore path
                gfx_surface_set_color_key(gui_surface, color_key_pointer);
                if gfx_surface_blit(final_surface, destination_rectangle, gui_surface, source_rectangle, 0x8000) != 0
                {
                    unsafe { *backend.add(GFX_RENDER_BACKEND_GUI_ERROR_LATCH_OFFSET) = 1 };
                    return 0;
                }
            }
        }
        else if gfx_surface_blit(final_surface, destination_rectangle, gui_surface, source_rectangle, 0) != 0
        {
            unsafe { *backend.add(GFX_RENDER_BACKEND_GUI_ERROR_LATCH_OFFSET) = 1 };
            return 0;
        }

        unsafe { *backend.add(GFX_RENDER_BACKEND_GUI_COMPOSITED_LATCH_OFFSET) = 1 };
    }

    return 1;
}

unsafe extern "cdecl" fn hook_render_camera_window_landscape(registers: *mut Registers, original: usize, graphics_base: usize) -> usize
{
    type RenderCameraWindowLandscapeFunction = unsafe extern "cdecl" fn(i32, i32) -> u8;
    let original_function: RenderCameraWindowLandscapeFunction = unsafe { std::mem::transmute(original) };
    let registers_reference = unsafe { &*registers };
    let tile_x = unsafe { registers_reference.get_arg(1) } as i32;
    let tile_y = unsafe { registers_reference.get_arg(2) } as i32;

    // Is hardware rendering enabled?
    let configuration_flags = unsafe { *((graphics_base + GFX_ACTIVE_RENDER_CONFIGURATION + 4) as *const u32) };
    // Is backend even initialized? (should always be true if hardware rendering is enabled, but still check just to be sure)
    let backend = unsafe { *((graphics_base + GFX_RENDER_BACKEND_POINTER) as *const *mut c_void) };

    if !backend.is_null() && (configuration_flags & 1) != 0
    {
        let hardware_initialization_done = unsafe { *(backend as *const u8).add(GFX_RENDER_BACKEND_HARDWARE_INITIALIZATION_DONE_OFFSET) };
        let direct3d_device = unsafe { *(backend.byte_add(GFX_RENDER_BACKEND_DIRECT3D_LANDSCAPE_DEVICE_OFFSET) as *const *mut c_void) };

        // Surfaces are not stored as IDirectDrawSurface7*, they are stored as Settlers 4's own wrapper objects Gfx_Surface
        let cache_surface_wrapper = unsafe { *(backend.byte_add(GFX_RENDER_BACKEND_LANDSCAPE_CACHE_SURFACE_OFFSET as usize) as *const *mut c_void) };
        let final_surface_wrapper = unsafe { *(backend.byte_add(GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET as usize) as *const *mut c_void) };

        if hardware_initialization_done != 0 && !direct3d_device.is_null() && !cache_surface_wrapper.is_null() && !final_surface_wrapper.is_null()
        {
            // Get IDirectDrawSurface7* out of the wrappers
            let landscape_raw = get_raw_directdraw7_surface(cache_surface_wrapper);
            let final_raw = get_raw_directdraw7_surface(final_surface_wrapper);

            if !landscape_raw.is_null() && !final_raw.is_null() && direct3d7_set_render_target(direct3d_device, final_raw) == 0
            {
                // Calling direct3d7_set_render_target resets the dimensions of the render target back to full viewport.
                // So we have got to change them back to the small camera window dimensions.
                type SetHardwareViewportRectanglesFunction = unsafe extern "thiscall" fn(*mut c_void, i32, i32, i32, i32);
                let set_viewport: SetHardwareViewportRectanglesFunction = unsafe { std::mem::transmute(graphics_base + GFX_SET_HARDWARE_VIEWPORT_RECTANGLES_FUNCTION) };
                let camera_window_x = unsafe { *((graphics_base + GFX_CAMERA_WINDOW_SCREEN_X) as *const i32) };
                let camera_window_y = unsafe { *((graphics_base + GFX_CAMERA_WINDOW_SCREEN_Y) as *const i32) };
                let camera_window_width = unsafe { *((graphics_base + GFX_CAMERA_WINDOW_WIDTH) as *const i32) };
                let camera_window_height = unsafe { *((graphics_base + GFX_CAMERA_WINDOW_HEIGHT) as *const i32) };
                unsafe { set_viewport(backend, camera_window_x, camera_window_y, camera_window_width, camera_window_height) };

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

pub fn install_in_game_hd() -> bool
{
    let main_base = unsafe { GetModuleHandleA(b"S4_Main.exe\0".as_ptr()) } as usize;
    let graphics_base = unsafe { GetModuleHandleA(b"GfxEngine.dll\0".as_ptr()) } as usize;
    let gui_base = unsafe { GetModuleHandleA(b"GuiEngine2.dll\0".as_ptr()) } as usize;

    let width: u32 = 1920;
    let height: u32 = 1080;

    let width_bytes = width.to_le_bytes();
    let height_bytes = height.to_le_bytes();

    // The game supports 3 resolution modes which dictate what the left panel contains
    // 1. 800x600 // Only buildings
    // 2. 1024x768 // buildings + resources
    // 3. 1280x1024 // buildings + resources + mini view
    // Here I modify the immediates for mode 3 inside the graphics dynamic link library. This is what dictates the render size of the game,
    // but the 1280x1024 still shows up in the game
    let mut success: bool = write_text_section(graphics_base + GFX_MODE_3_WIDTH_IMMEDIATE, &width_bytes);
    success &= write_text_section(graphics_base + GFX_MODE_3_HEIGHT_IMMEDIATE, &height_bytes);

    // I also modify the sizes for mode 3 inside S4_Main executable. They don't seem to do much and it works without this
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
    // Make the graphics engine render the map starting from X=0 instead of X=212
    success &= write_text_section(gui_base + GUI_SET_WIDTH_OF_LEFT_GUI_BORDER_ARGUMENT, &zero_bytes);

    // Tell S4_Main.exe viewport left edge is 0 (enables mouse input at X < 210 in the bottom left gap)
    // It's fine for gameplay because the left panel is GUI and GUI swallows input events before they're passed
    // down to the gameplay loop
    success &= write_text_section(main_base + S4_MAIN_VIEWPORT_LEFT_EDGE_ARGUMENT, &zero_bytes);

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
    success &= write_text_section(graphics_base + GFX_RENDER_CAMERA_WINDOW_IS_LOST_SURFACE_IMMEDIATE, &final_render_surface_offset);
    success &= write_text_section(graphics_base + GFX_RENDER_CAMERA_WINDOW_BLIT_SURFACE_IMMEDIATE, &final_render_surface_offset);
    success &= write_text_section(graphics_base + GFX_RENDER_CAMERA_WINDOW_LOCK_SURFACE_IMMEDIATE, &final_render_surface_offset);
    success &= write_text_section(graphics_base + GFX_RENDER_CAMERA_WINDOW_UNLOCK_SURFACE_IMMEDIATE, &final_render_surface_offset);

    // Since we no longer draw to the landscape cache, skip redundant +0x38 -> +0x3C small camera window blit at 0x18C05940 (xor edi, edi; jmp short 0x18C0598A; nop)
    // We xor edi because that's where the result of the blit is stored, 0 means success
    let skip_small_camera_cache_to_final_blit = [0x33u8, 0xFF, 0xEB, 0x46, 0x90];
    success &= write_text_section(graphics_base + GFX_RENDER_CAMERA_WINDOW_BLIT_INSTRUCTION, &skip_small_camera_cache_to_final_blit);

    // In Hardware Landscape mode (LandscapeHardware = 1), the 4 software byte patches above don't redirect Direct3D7 drawing.
    // Hook Gfx_RenderCameraWindowLandscape to switch direct3DDevicePointer's render target to +0x3C during small camera window rendering.
    success &= install_return_hook(
        graphics_base + GFX_RENDER_CAMERA_WINDOW_LANDSCAPE_FUNCTION,
        hook_render_camera_window_landscape,
        graphics_base,
        &CAMERA_WINDOW_HOOK,
    );

    // Replace checkerboard shadow dithering with real 16bit alpha blending across all software shadows
    success &= install_software_shadow_hooks(graphics_base);

    // Also replace the GUI dithering with transparency. It's a bit more tricky than shadows, because the game has no
    // compositing pass for transparency. What it did is marked pixels with a special value (0x001F) and skipped them during
    // copying the GUI to the final image. So what I did is mark the pixels with another special value (0x001E), during the final
    // copy pass, I just darken them using the shadow lookup

    // So first install hooks to write 0x001E instead of 0x001F checkerboard to transparent GUI elements
    success &= install_return_hook(
        gui_base + GUI_FILL_STIPPLE_RECTANGLE_16_FUNCTION,
        hook_fill_stipple_rectangle_16,
        gui_base,
        &GUI_STIPPLE_HOOK,
    );
    success &= install_return_hook(
        gui_base + GUI_FILL_CHECKER_RECTANGLE_16_FUNCTION,
        hook_fill_checker_rectangle_16,
        gui_base,
        &GUI_CHECKER_HOOK,
    );

    // And then hook the final copy pass to composite these pixels onto the final image
    success &= install_return_hook(
        graphics_base + GFX_COMPOSITE_VISIBLE_GUI_SURFACES_FUNCTION,
        hook_composite_visible_gui_surfaces,
        graphics_base,
        &GUI_COMPOSITE_HOOK,
    );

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