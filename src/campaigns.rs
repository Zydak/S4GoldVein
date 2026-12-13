use std::{
    ptr::null_mut,
    sync::atomic::{AtomicPtr, AtomicU8, Ordering},
};

use ilhook::x86::{HookPoint, Registers};

use crate::utility::*;

static CAMPAIGN_GET_PROGRESS_HOOK: AtomicPtr<HookPoint> = AtomicPtr::new(null_mut());
static CAMPAIGN_UNLOCK_COUNTS: [AtomicU8; CAMPAIGN_COUNT] = [
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
    AtomicU8::new(0),
];

unsafe extern "cdecl" fn hook_campaign_get_progress(
    registers: *mut Registers,
    original: usize,
    main_base: usize,
) -> usize {
    type CampaignGetProgressFn = unsafe extern "cdecl" fn(i32) -> i32;
    let original_fn: CampaignGetProgressFn = unsafe { std::mem::transmute(original) };

    let regs = unsafe { &*registers };
    let return_address = unsafe { *(regs.esp as *const usize) };
    let campaign_id = unsafe { regs.get_arg(1) } as i32;

    // Preserve real saved progress in Config\MiscData2.cfg when completing missions.
    let is_save_call = return_address == main_base + S4_MAIN_CAMPAIGN_MATCH_FINISHED_CALL_RETURN
        || return_address == main_base + S4_MAIN_CAMPAIGN_SET_PROGRESS_CALL_RETURN;

    if is_save_call || !(1..=CAMPAIGN_COUNT as i32).contains(&campaign_id) {
        return unsafe { original_fn(campaign_id) as usize };
    }

    let idx = (campaign_id - 1) as usize;
    let configured = CAMPAIGN_UNLOCK_COUNTS[idx].load(Ordering::Relaxed);
    let max_missions = CAMPAIGN_MAX_MISSIONS[idx];

    if campaign_id == 10 {
        // MD_Bonus expects 0 (hidden) or != 0 (visible).
        return usize::from(configured != 0);
    }

    let clamped = configured.clamp(1, max_missions);
    return (clamped - 1) as usize;
}

// Hooks Campaign_GetProgress in S4_Main.exe so campaign selection menus use the launcher's configured unlock counts.
pub fn install_campaign_unlocks(
    launcher_settings: &LauncherSettings,
) -> Result<(), Box<dyn std::error::Error>> {
    let main_base = require_module(b"S4_Main.exe\0", "S4_Main.exe")?;
    let target = main_base + S4_MAIN_CAMPAIGN_GET_PROGRESS_FUNCTION;

    let expected_prologue: [u8; 6] = [0x53, 0x56, 0x8B, 0x74, 0x24, 0x0C];
    let actual_prologue =
        unsafe { std::slice::from_raw_parts(target as *const u8, expected_prologue.len()) };
    if actual_prologue != expected_prologue {
        return Err(format!("Campaign_GetProgress prologue mismatch at {target:#X}: expected {expected_prologue:?}, got {actual_prologue:?}").into());
    }

    for i in 0..CAMPAIGN_COUNT {
        let raw = launcher_settings.campaign_unlock_counts[i];
        let max_val = CAMPAIGN_MAX_MISSIONS[i];
        let min_val = if i + 1 == 10 { 0 } else { 1 };
        CAMPAIGN_UNLOCK_COUNTS[i].store(raw.clamp(min_val, max_val), Ordering::Relaxed);
    }

    println!(
        "[CAMPAIGN] Hooking Campaign_GetProgress at {target:#X}; counts={:?}",
        launcher_settings.campaign_unlock_counts
    );
    install_return_hook(
        target,
        hook_campaign_get_progress,
        main_base,
        &CAMPAIGN_GET_PROGRESS_HOOK,
    )
}
