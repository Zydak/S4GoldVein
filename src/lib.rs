#![cfg_attr(debug_assertions, allow(dead_code, unused_variables, unused_imports))]

mod utility;
mod transparency;
mod in_game_hd;
mod direct3d11_presenter;
mod direct3d11_wrapper;

use utility::*;

fn disable_intro_videos() -> bool
{
    let main_base = unsafe { GetModuleHandleA(b"S4_Main.exe\0".as_ptr()) } as usize;
    return write_text_section(main_base + S4_MAIN_STARTUP_INTRO_TRAILERS_GATE_JUMP, &[0xE9, 0xAE, 0x00, 0x00, 0x00, 0x90]);
}

#[unsafe(no_mangle)]
#[allow(non_snake_case)]
pub unsafe extern "system" fn DllMain(_hinst_dll: HINSTANCE, fdw_reason: DWORD, _lpv_reserved: LPVOID) -> BOOL
{
    unsafe { AllocConsole(); }
    if fdw_reason == DLL_PROCESS_ATTACH
    {
        // Windows API has inverted return code for whatever reason :p. 0 means error otherwise success, who tf designed this shit
        return (disable_intro_videos() && 
            in_game_hd::install_in_game_hd()
            && transparency::install_transparency_no_dither()
            && direct3d11_wrapper::install_direct3d11_display_wrapper()) as i32;
    }

    return 1;
}