use std::{
    ptr::null_mut,
    sync::atomic::{AtomicPtr, Ordering},
};

use ilhook::x86::{HookPoint, Registers};

use crate::utility::*;

const EVENT_KEY_DOWN: u32 = 0x0B;
const VK_OEM_PLUS: u32 = 0xBB;
const VK_OEM_MINUS: u32 = 0xBD;
const MODIFIER_CTRL_ALT_MASK: u32 = 0x18;
const GAME_TYPE_MULTIPLAYER: u32 = 2;
const GAME_SPEED_MIN: u32 = 1;
const GAME_SPEED_MAX: u32 = 10;

static GAME_STATE_HANDLE_EVENT_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());

#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(uPeriod: u32) -> u32;
}

fn describe_speed(speed: u32) -> (&'static str, u32) {
    match speed {
        1 => ("1.0x", 71),
        2 => ("1.5x", 47),
        3 => ("2.0x", 35),
        4 => ("3.0x", 23),
        5 => ("4.0x", 17),
        6 => ("5.0x", 14),
        7 => ("6.0x", 11),
        8 => ("7.0x", 10),
        9 => ("8.0x", 8),
        10 => ("9.0x", 7),
        _ => ("ERROR in speed? Defaulting to 1.0x", 71),
    }
}

fn step_speed(current: u32, delta: i32) -> Option<u32> {
    let clamped = current.clamp(GAME_SPEED_MIN, GAME_SPEED_MAX) as i32;
    let next = (clamped + delta).clamp(GAME_SPEED_MIN as i32, GAME_SPEED_MAX as i32) as u32;
    if next != current { Some(next) } else { None }
}

fn is_multiplayer_game(main_base: usize) -> bool {
    unsafe {
        let settings_ptr = *((main_base + S4_MAIN_GAME_SETTINGS_POINTER) as *const usize);
        settings_ptr != 0 && *((settings_ptr + 0x290) as *const u32) == GAME_TYPE_MULTIPLAYER
    }
}

unsafe extern "cdecl" fn hook_game_state_handle_event(
    registers: *mut Registers,
    original: usize,
    main_base: usize,
) -> usize {
    type HandleEventFn = unsafe extern "thiscall" fn(usize, usize) -> u8;
    let original_fn: HandleEventFn = unsafe { std::mem::transmute(original) };

    let regs = unsafe { &*registers };
    let this_ptr = regs.ecx as usize;
    let event_ptr = unsafe { regs.get_arg(1) } as usize;

    if event_ptr != 0 && this_ptr != 0 {
        let event_type = unsafe { *((event_ptr + 4) as *const u32) };
        let vkey = unsafe { *((event_ptr + 8) as *const u32) };
        let modifiers = unsafe { *((event_ptr + 12) as *const u32) };

        if event_type == EVENT_KEY_DOWN
            && (modifiers & MODIFIER_CTRL_ALT_MASK) == 0
            && (vkey == VK_OEM_PLUS || vkey == VK_OEM_MINUS)
        {
            let hotkeys_blocked = unsafe { *((this_ptr + 0xD8) as *const u8) } != 0;
            if !hotkeys_blocked && !is_multiplayer_game(main_base) {
                let speed_ptr = (main_base + S4_MAIN_GAME_SPEED) as *mut u32;
                let current = unsafe { *speed_ptr };
                let delta = if vkey == VK_OEM_PLUS { 1 } else { -1 };
                if let Some(next) = step_speed(current, delta) {
                    unsafe { *speed_ptr = next };
                    let (label, tick_ms) = describe_speed(next);
                    println!(
                        "[SPEED] Game speed changed: {label} (g_S4_GameSpeed={next}, {tick_ms} ms/tick)"
                    );
                }
                return 1;
            }
        }
    }

    unsafe { original_fn(this_ptr, event_ptr) as usize }
}

// Hooks CStateGame::HandleEvent to expose +/- speed hotkeys and sets 1ms timer resolution so 2x+ ticks stay smooth.
pub fn install_game_speed() -> Result<(), Box<dyn std::error::Error>> {
    let timer_res = unsafe { timeBeginPeriod(1) };
    if timer_res == 0 {
        println!("[SPEED] Enabled 1ms multimedia timer precision (timeBeginPeriod(1))");
    } else {
        println!("[SPEED] Warning: timeBeginPeriod(1) returned {timer_res}");
    }

    let main_base = require_module(b"S4_Main.exe\0", "S4_Main.exe")?;
    let target = main_base + S4_MAIN_GAME_STATE_HANDLE_EVENT_FUNCTION;

    let expected_prologue: [u8; 6] = [0x55, 0x8B, 0xEC, 0x6A, 0xFF, 0x68];
    let actual_prologue =
        unsafe { std::slice::from_raw_parts(target as *const u8, expected_prologue.len()) };
    if actual_prologue != expected_prologue {
        return Err(format!(
            "S4_GameStateHandleEvent prologue mismatch at {target:#X}: expected {expected_prologue:?}, got {actual_prologue:?}"
        )
        .into());
    }

    println!("[SPEED] Hooking S4_GameStateHandleEvent at {target:#X} (+ / - hotkeys)");
    install_return_hook_with_stack_cleanup(
        target,
        4,
        hook_game_state_handle_event,
        main_base,
        &GAME_STATE_HANDLE_EVENT_HOOK,
    )
}
