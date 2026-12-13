use crate::utility::*;
use ilhook::x86::{HookPoint, Registers};
use std::{
    ffi::c_void,
    ptr::null_mut,
    sync::{
        Mutex,
        atomic::{AtomicPtr, AtomicUsize, Ordering},
    },
};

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
struct GuiSurfaceDescription {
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
fn build_shadow_lookup_table(is_rgb565: bool) -> *mut u16 {
    let mut table = vec![0u16; 65536];

    let red_mask = if is_rgb565 {
        0b1111100000000000
    } else {
        0b0111110000000000
    };
    let green_mask = if is_rgb565 {
        0b0000011111100000
    } else {
        0b0000001111100000
    };
    let blue_mask = 0b0000000000011111;

    let red_shift = if is_rgb565 { 11 } else { 10 };

    let shadow_keep_percentage = 1.0f32 - SHADOW_DISCARD_PERCENTAGE;

    for raw in 0..65536u32 {
        let red = (raw & red_mask) >> red_shift;
        let green = (raw & green_mask) >> 5;
        let blue = raw & blue_mask;

        let darkened_red = (red as f32 * shadow_keep_percentage).round() as u32;
        let darkened_green = (green as f32 * shadow_keep_percentage).round() as u32;
        let darkened_blue = (blue as f32 * shadow_keep_percentage).round() as u32;

        table[raw as usize] =
            ((darkened_red << red_shift) | (darkened_green << 5) | darkened_blue) as u16;
    }

    return Box::into_raw(table.into_boxed_slice()) as *mut u16;
}

// g_Gfx_PixelFormatMode isn't initialized yet at DllMain time, so both modes are prebuilt
// RGB565 (mode 2) and RGB555 (mode 1) and picked at draw time instead.
#[inline]
fn active_shadow_lookup_table(graphics_base: usize) -> *const u16 {
    let pixel_format = unsafe { *((graphics_base + GFX_PIXEL_FORMAT_MODE) as *const u32) };
    let table_pointer = if pixel_format == 2 {
        SHADOW_LOOKUP_TABLE_565_POINTER.load(Ordering::Relaxed)
    } else {
        SHADOW_LOOKUP_TABLE_555_POINTER.load(Ordering::Relaxed)
    };

    return table_pointer;
}

// S4 uses that if the shadow is fully on screen. All the zoom math runs once before this and all that's left to do is
// shade the pixel without any bounds checking
unsafe extern "cdecl" fn hook_software_shadow_unclipped(
    registers: *mut Registers,
    _original: usize,
    resume_address: usize,
) -> usize {
    let registers_reference = unsafe { &mut *registers };
    let graphics_base = GFX_BASE_ADDRESS.load(Ordering::Relaxed);
    let lookup_table = active_shadow_lookup_table(graphics_base);
    let destination = registers_reference.edi as *mut u16;
    let count = registers_reference.edx as usize;

    for pixel_index in 0..count {
        let pixel_pointer = unsafe { destination.add(pixel_index) };
        unsafe { *pixel_pointer = *lookup_table.add(*pixel_pointer as usize) };
    }

    // EDI is a counter here, it has to advance to a position after the sprite after this call
    registers_reference.edi = unsafe { destination.add(count) } as u32;
    return resume_address;
}

// This is for shadows that are partially visible on screen (clipped). Bounds check for each pixel is needed here
unsafe extern "cdecl" fn hook_software_shadow_clipped(
    registers: *mut Registers,
    _original: usize,
    resume_address: usize,
) -> usize {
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
    for _ in 0..texel_count {
        zoom_accumulator = zoom_accumulator.wrapping_add(zoom_step);
        while zoom_accumulator >= 0 {
            // Draw only if on screen
            if destination_address >= clip_left && destination_address < clip_right {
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
fn install_software_shadow_hooks(graphics_base: usize) -> Result<(), Box<dyn std::error::Error>> {
    GFX_BASE_ADDRESS.store(graphics_base, Ordering::Relaxed);

    let Some(text) = find_text_section(graphics_base) else {
        return Err("Failed to find text section!".into());
    };

    let text_start = text.as_ptr() as usize;
    let Ok(mut hooks) = SOFTWARE_SHADOW_HOOKS.lock() else {
        return Err("Failed to lock SOFTWARE_SHADOW_HOOKS mutex? Should never happen.".into());
    };

    // Clipped pattern: test dword_18CB7E14, 1; jz +2; neg edx; dec eax; jz rel32
    // Note: The Windows Portable Executable loader may relocate the address in the test instruction
    // so build the 4 address bytes using live graphics_base instead of hardcoded address.
    let row_y_bytes = ((graphics_base + GFX_SHADOW_ROW_Y) as u32).to_le_bytes();
    let clipped_pattern = [
        0xF7u8,
        0x05,
        row_y_bytes[0],
        row_y_bytes[1],
        row_y_bytes[2],
        row_y_bytes[3],
        0x01,
        0x00,
        0x00,
        0x00,
        0x74,
        0x02,
        0xF7,
        0xDA,
        0x48,
        0x0F,
        0x84,
    ];

    // Unclipped pattern: and ebp, 2; and eax, 2; xor ebp, eax, then at +0x43 mov edi, ebp; xor eax, eax.
    let unclipped_pattern = [0x83u8, 0xE5, 0x02, 0x83, 0xE0, 0x02, 0x33, 0xE8];
    let unclipped_end = [0x8Bu8, 0xFD, 0x33, 0xC0];

    // Collect all sites before patching .text so we don't mutate memory while holding an immutable slice over it
    let mut clipped_sites: Vec<(usize, usize)> = Vec::new();
    let mut unclipped_sites: Vec<(usize, usize)> = Vec::new();

    let mut offset = 0usize;
    while offset + 21 <= text.len() {
        if text[offset..offset + 17] == clipped_pattern {
            let hook_address = text_start + offset;
            let relative_jump_offset = i32::from_le_bytes([
                text[offset + 17],
                text[offset + 18],
                text[offset + 19],
                text[offset + 20],
            ]);
            let resume_address = (hook_address + 21).wrapping_add(relative_jump_offset as usize);
            clipped_sites.push((hook_address, resume_address));
            offset += 21;
            continue;
        }

        if offset + 0x47 <= text.len()
            && text[offset..offset + 8] == unclipped_pattern
            && text[offset + 0x43..offset + 0x47] == unclipped_end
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

    if clipped_sites.is_empty() || unclipped_sites.is_empty() {
        return Err("Failed to find any software shadow hook sites? Wtf".into());
    }

    let clipped_count = clipped_sites.len();
    let unclipped_count = unclipped_sites.len();

    for (hook_address, resume_address) in clipped_sites {
        install_jump_to_return_hook(
            hook_address,
            resume_address,
            hook_software_shadow_clipped,
            &mut hooks,
        )?;
    }

    for (hook_address, resume_address) in unclipped_sites {
        install_jump_to_return_hook(
            hook_address,
            resume_address,
            hook_software_shadow_unclipped,
            &mut hooks,
        )?;
    }

    println!(
        "[Transparency] Hooked {clipped_count} clipped + {unclipped_count} unclipped shadow loops"
    );
    return Ok(());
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
) -> bool {
    let copy_width = (destination_rectangle.right - destination_rectangle.left)
        .min(source_rectangle.right - source_rectangle.left);
    let copy_height = (destination_rectangle.bottom - destination_rectangle.top)
        .min(source_rectangle.bottom - source_rectangle.top);
    if copy_width <= 0 || copy_height <= 0 {
        return true;
    }

    let mut destination_pitch = 0u32;
    let mut destination_pixels: *mut u16 = null_mut();
    if gfx_surface_lock(
        final_surface,
        &mut destination_pitch,
        &mut destination_pixels,
    ) != 0
        || destination_pixels.is_null()
    {
        return false;
    }

    let mut source_pitch = 0u32;
    let mut source_pixels: *mut u16 = null_mut();
    if gfx_surface_lock(gui_surface, &mut source_pitch, &mut source_pixels) != 0
        || source_pixels.is_null()
    {
        gfx_surface_unlock(final_surface);
        return false;
    }

    for row in 0..copy_height {
        let source_row_pointer = unsafe {
            (source_pixels as *const u8)
                .offset((source_rectangle.top + row) as isize * source_pitch as isize)
                as *const u16
        };
        let destination_row_pointer = unsafe {
            (destination_pixels as *mut u8)
                .offset((destination_rectangle.top + row) as isize * destination_pitch as isize)
                as *mut u16
        };

        for column in 0..copy_width {
            let source_pixel =
                unsafe { *source_row_pointer.offset((source_rectangle.left + column) as isize) };
            if source_pixel == color_key {
                continue;
            }

            let destination_pixel_pointer = unsafe {
                destination_row_pointer.offset((destination_rectangle.left + column) as isize)
            };
            if source_pixel == GUI_TRANSPARENCY_KEY {
                unsafe {
                    *destination_pixel_pointer =
                        *lookup_table.add(*destination_pixel_pointer as usize)
                };
            } else {
                unsafe { *destination_pixel_pointer = source_pixel };
            }
        }
    }

    gfx_surface_unlock(gui_surface);
    gfx_surface_unlock(final_surface);
    return true;
}

#[inline]
unsafe fn read_gui_rectangle_arguments(
    registers: &Registers,
) -> (*mut u8, isize, i32, i32, i32, i32) {
    let surface_pointer = unsafe { registers.get_arg(1) } as *mut u8;
    let pitch_bytes = unsafe { registers.get_arg(2) } as isize;
    let x = unsafe { registers.get_arg(3) } as i32;
    let y = unsafe { registers.get_arg(4) } as i32;
    let width = unsafe { registers.get_arg(5) } as i32;
    let height = unsafe { registers.get_arg(6) } as i32;

    return (surface_pointer, pitch_bytes, x, y, width, height);
}

#[inline]
unsafe fn fill_gui_rectangle_u16(
    surface_pointer: *mut u8,
    pitch_bytes: isize,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    color: u16,
) {
    if surface_pointer.is_null() || width <= 0 || height <= 0 {
        return;
    }

    for row in 0..height {
        let row_pointer =
            unsafe { surface_pointer.offset((y + row) as isize * pitch_bytes) as *mut u16 };
        for column in 0..width {
            unsafe { *row_pointer.offset((x + column) as isize) = color };
        }
    }
}

// Replaces GuiEngine_FillStippleRectangle16 (called for extended tooltips and initial translucent dialog backgrounds).
// Fills the offscreen rectangle solidly with GUI_TRANSPARENCY_KEY instead of alternating 0x0000 / 0x001F pixels.
unsafe extern "cdecl" fn hook_fill_stipple_rectangle_16(
    registers: *mut Registers,
    _original: usize,
    _user_data: usize,
) -> usize {
    let (surface_pointer, pitch_bytes, x, y, width, height) =
        unsafe { read_gui_rectangle_arguments(&*registers) };
    unsafe {
        fill_gui_rectangle_u16(
            surface_pointer,
            pitch_bytes,
            x,
            y,
            width,
            height,
            GUI_TRANSPARENCY_KEY,
        )
    };
    return 0;
}

// Replaces GuiEngine_FillCheckerRectangle16 when clearing with translucent control backgrounds ((0, 31) or (31, 0)).
// Every time a control inside a dialog (such as the message log bar) updates its text or buttons,
// GuiEngine_DrawControlPixels calls this to erase the old control area before redrawing, so without this hook
// every control update would paint a (0, 31) checkerboard right back on top of our sentinel background.
unsafe extern "cdecl" fn hook_fill_checker_rectangle_16(
    registers: *mut Registers,
    original: usize,
    _user_data: usize,
) -> usize {
    type FillCheckerRectangleFunction =
        unsafe extern "cdecl" fn(*mut u8, isize, i32, i32, i32, i32, i32, i32) -> u64;

    let registers_reference = unsafe { &*registers };
    let (surface_pointer, pitch_bytes, x, y, width, height) =
        unsafe { read_gui_rectangle_arguments(registers_reference) };
    let color1 = (unsafe { registers_reference.get_arg(7) } & 0xFFFF) as u16;
    let color2 = (unsafe { registers_reference.get_arg(8) } & 0xFFFF) as u16;

    if (color1 == 0 && color2 == 31) || (color1 == 31 && color2 == 0) {
        unsafe {
            fill_gui_rectangle_u16(
                surface_pointer,
                pitch_bytes,
                x,
                y,
                width,
                height,
                GUI_TRANSPARENCY_KEY,
            )
        };
        return 0;
    }

    let original_function: FillCheckerRectangleFunction = unsafe { std::mem::transmute(original) };
    return unsafe {
        original_function(
            surface_pointer,
            pitch_bytes,
            x,
            y,
            width,
            height,
            color1 as i32,
            color2 as i32,
        ) as usize
    };
}

// Replaces Gfx_CompositeVisibleGuiSurfaces for normal rendering ((configuration_flags & 0x40) == 0).
// Opaque panels (use_color_key == 0) still use the fast DirectDraw Blit, while the special semi transparent slots (!= 0)
// go through alpha_composite_gui_surface so our key pixels smoothly darken the live world underneath instead of dithering.
unsafe extern "cdecl" fn hook_composite_visible_gui_surfaces(
    _registers: *mut Registers,
    original: usize,
    graphics_base: usize,
) -> usize {
    type CompositeGuiFunction = unsafe extern "cdecl" fn() -> u8;
    let original_function: CompositeGuiFunction = unsafe { std::mem::transmute(original) };

    // Bit 0x40 is fullscreen video playback mode for cutscenes, which composites slots 0/1 differently, so let the engine handle that path
    let configuration_flags =
        unsafe { *((graphics_base + GFX_ACTIVE_RENDER_CONFIGURATION + 4) as *const u32) };
    if (configuration_flags & 0x40) != 0 {
        return unsafe { original_function() as usize };
    }

    let backend = unsafe { *((graphics_base + GFX_RENDER_BACKEND_POINTER) as *const *mut u8) };
    if backend.is_null() {
        return 1;
    }

    let final_surface = unsafe {
        *(backend.add(GFX_RENDER_BACKEND_FINAL_RENDER_SURFACE_OFFSET as usize)
            as *const *mut c_void)
    };
    if final_surface.is_null() {
        return 1;
    }

    let output_width = unsafe { *((graphics_base + GFX_OUTPUT_WIDTH) as *const i32) };
    let output_height = unsafe { *((graphics_base + GFX_OUTPUT_HEIGHT) as *const i32) };
    let color_key_pointer = (graphics_base + GFX_GUI_SOURCE_COLOR_KEY_BLUE) as *const c_void;
    let color_key = (unsafe { *(color_key_pointer as *const u32) } & 0xFFFF) as u16;
    let lookup_table = active_shadow_lookup_table(graphics_base);

    let gui_surfaces =
        unsafe { backend.add(GFX_RENDER_BACKEND_GUI_SURFACES_OFFSET) as *const *mut c_void };
    let descriptions =
        (graphics_base + GFX_GUI_SURFACE_DESCRIPTIONS) as *const GuiSurfaceDescription;
    let visible_flags = (graphics_base + GFX_GUI_SURFACE_VISIBLE_FLAGS) as *const u8;
    let destination_rectangles =
        (graphics_base + GFX_GUI_CLIPPED_DESTINATION_RECTANGLES) as *const GuiRectangle;
    let source_rectangles =
        (graphics_base + GFX_GUI_CLIPPED_SOURCE_RECTANGLES) as *const GuiRectangle;

    for slot in 0..GFX_GUI_SURFACE_SLOT_COUNT {
        let gui_surface = unsafe { *gui_surfaces.add(slot) };
        let is_visible = unsafe { *visible_flags.add(slot) } != 0;
        let description = unsafe { &*descriptions.add(slot) };

        if gui_surface.is_null()
            || !is_visible
            || description.top >= output_height
            || description.left >= output_width
        {
            continue;
        }

        let destination_rectangle = unsafe { &*destination_rectangles.add(slot) };
        let source_rectangle = unsafe { &*source_rectangles.add(slot) };

        if description.use_color_key != 0 {
            let composited = unsafe {
                alpha_composite_gui_surface(
                    final_surface,
                    gui_surface,
                    destination_rectangle,
                    source_rectangle,
                    color_key,
                    lookup_table,
                )
            };
            if !composited {
                // Fall back to DirectDraw color key blit if Lock failed (such as surface lost) so Settlers 4 triggers its normal restore path
                gfx_surface_set_color_key(gui_surface, color_key_pointer);
                if gfx_surface_blit(
                    final_surface,
                    destination_rectangle,
                    gui_surface,
                    source_rectangle,
                    0x8000,
                ) != 0
                {
                    unsafe { *backend.add(GFX_RENDER_BACKEND_GUI_ERROR_LATCH_OFFSET) = 1 };
                    return 0;
                }
            }
        } else if gfx_surface_blit(
            final_surface,
            destination_rectangle,
            gui_surface,
            source_rectangle,
            0,
        ) != 0
        {
            unsafe { *backend.add(GFX_RENDER_BACKEND_GUI_ERROR_LATCH_OFFSET) = 1 };
            return 0;
        }

        unsafe { *backend.add(GFX_RENDER_BACKEND_GUI_COMPOSITED_LATCH_OFFSET) = 1 };
    }

    return 1;
}

pub fn install_transparency_no_dither(
    launcher_settings: &LauncherSettings,
) -> Result<(), Box<dyn std::error::Error>> {
    let gfx_base = require_module(b"GfxEngine.dll\0", "GfxEngine.dll")?;
    let gui_base = require_module(b"GuiEngine2.dll\0", "GuiEngine2.dll")?;

    if SHADOW_LOOKUP_TABLE_565_POINTER
        .load(Ordering::Relaxed)
        .is_null()
    {
        SHADOW_LOOKUP_TABLE_565_POINTER.store(build_shadow_lookup_table(true), Ordering::Release);
    }
    if SHADOW_LOOKUP_TABLE_555_POINTER
        .load(Ordering::Relaxed)
        .is_null()
    {
        SHADOW_LOOKUP_TABLE_555_POINTER.store(build_shadow_lookup_table(false), Ordering::Release);
    }

    if launcher_settings.transparent_shadows {
        // Replace checkerboard shadow dithering with real 16bit alpha blending across all software shadows
        install_software_shadow_hooks(gfx_base)?;
    }

    if launcher_settings.transparent_ui {
        // Also replace the GUI dithering with transparency. It's a bit more tricky than shadows, because the game has no
        // compositing pass for gui transparency. What it did is marked pixels with a special value (0x001F) and skipped them during
        // copying the GUI to the final image. So what I did is mark the pixels with another special value (0x001E), during the final
        // copy pass, I just darken them using the shadow lookup

        // So first install hooks to write 0x001E instead of 0x001F checkerboard to transparent GUI elements
        install_return_hook(
            gui_base + GUI_FILL_STIPPLE_RECTANGLE_16_FUNCTION,
            hook_fill_stipple_rectangle_16,
            gui_base,
            &GUI_STIPPLE_HOOK,
        )?;
        install_return_hook(
            gui_base + GUI_FILL_CHECKER_RECTANGLE_16_FUNCTION,
            hook_fill_checker_rectangle_16,
            gui_base,
            &GUI_CHECKER_HOOK,
        )?;

        // And then hook the final copy pass to composite these pixels onto the final image
        install_return_hook(
            gfx_base + GFX_COMPOSITE_VISIBLE_GUI_SURFACES_FUNCTION,
            hook_composite_visible_gui_surfaces,
            gfx_base,
            &GUI_COMPOSITE_HOOK,
        )?;
    }

    return Ok(());
}
