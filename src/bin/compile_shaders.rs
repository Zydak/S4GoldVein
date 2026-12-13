use std::{ffi::c_void, fs, process::ExitCode};
use windows::{
    Win32::Graphics::Direct3D::ID3DBlob,
    core::{HRESULT, PCSTR, s},
};

const SHADER_SOURCE_PATH: &str = "shaders/presenter.hlsl";
const VERTEX_OUTPUT_PATH: &str = "shaders/vertex_shader.cso";
const PIXEL_OUTPUT_PATH: &str = "shaders/pixel_shader.cso";

#[link(name = "d3dcompiler_47")]
unsafe extern "system" {
    fn D3DCompile(
        src_data: *const c_void,
        src_data_size: usize,
        source_name: PCSTR,
        defines: *const c_void,
        include: *const c_void,
        entrypoint: PCSTR,
        target: PCSTR,
        flags1: u32,
        flags2: u32,
        code: *mut Option<ID3DBlob>,
        error_msgs: *mut Option<ID3DBlob>,
    ) -> HRESULT;
}

// Compiles a single HLSL entry point into raw Direct3D bytecode so s4_mod does not need d3dcompiler_47 at runtime.
fn compile_shader_to_file(
    source: &[u8],
    entry_point: PCSTR,
    target_profile: PCSTR,
    output_path: &str,
) -> bool {
    let mut code_blob: Option<ID3DBlob> = None;
    let mut error_blob: Option<ID3DBlob> = None;

    let compile_result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            s!("shaders/presenter.hlsl"),
            std::ptr::null(),
            std::ptr::null(),
            entry_point,
            target_profile,
            0,
            0,
            &mut code_blob,
            &mut error_blob,
        )
    };

    if compile_result.is_err() {
        if let Some(blob) = error_blob {
            let error_bytes = unsafe {
                std::slice::from_raw_parts(
                    blob.GetBufferPointer().cast::<u8>(),
                    blob.GetBufferSize(),
                )
            };
            eprintln!(
                "Shader compilation failed ({}): {}",
                compile_result,
                String::from_utf8_lossy(error_bytes)
            );
        } else {
            eprintln!("Shader compilation failed: {}", compile_result);
        }
        return false;
    }

    let Some(blob) = code_blob else {
        eprintln!(
            "Shader compilation succeeded without producing a bytecode blob for {}",
            output_path
        );
        return false;
    };

    let compiled_bytes = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    if let Err(error) = fs::write(output_path, compiled_bytes) {
        eprintln!("Failed to write {}: {}", output_path, error);
        return false;
    }

    println!("Compiled {} ({} bytes)", output_path, compiled_bytes.len());
    return true;
}

fn main() -> ExitCode {
    let Ok(source_bytes) = fs::read(SHADER_SOURCE_PATH) else {
        eprintln!("Failed to read {}", SHADER_SOURCE_PATH);
        return ExitCode::FAILURE;
    };

    let vertex_ok = compile_shader_to_file(
        &source_bytes,
        s!("vertex_main"),
        s!("vs_4_0"),
        VERTEX_OUTPUT_PATH,
    );
    let pixel_ok = compile_shader_to_file(
        &source_bytes,
        s!("pixel_main"),
        s!("ps_4_0"),
        PIXEL_OUTPUT_PATH,
    );
    if !vertex_ok || !pixel_ok {
        return ExitCode::FAILURE;
    }

    return ExitCode::SUCCESS;
}
