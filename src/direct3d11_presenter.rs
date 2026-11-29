use windows::
{
    Win32::
    {
        Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::
        {
            Direct3D::
            {
                D3D11_SRV_DIMENSION_TEXTURE2D, D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1,
                D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Fxc::D3DCompile, ID3DBlob,
            },
            Direct3D11::
            {
                D3D11CreateDeviceAndSwapChain, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE,
                D3D11_CPU_ACCESS_WRITE, D3D11_CREATE_DEVICE_FLAG, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_WRITE_DISCARD,
                D3D11_SDK_VERSION, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV,
                D3D11_TEXTURE2D_DESC, D3D11_USAGE_DYNAMIC, D3D11_VIEWPORT, D3D11_BUFFER_DESC, ID3D11Buffer,
                ID3D11Device, ID3D11DeviceContext, ID3D11PixelShader, ID3D11RenderTargetView, ID3D11ShaderResourceView,
                ID3D11Texture2D, ID3D11VertexShader,
            },
            Dxgi::
            {
                Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16_UINT, DXGI_RATIONAL, DXGI_SAMPLE_DESC},
                DXGI_MWA_NO_ALT_ENTER, DXGI_MWA_NO_WINDOW_CHANGES, DXGI_PRESENT, DXGI_SWAP_CHAIN_DESC,
                DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_DISCARD, DXGI_SWAP_EFFECT_FLIP_DISCARD,
                DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice, IDXGIFactory, IDXGISwapChain,
            },
            Gdi::{GetMonitorInfoA, MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromWindow, ScreenToClient},
        },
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


const DEFAULT_WINDOW_WIDTH: i32 = 800;
const DEFAULT_WINDOW_HEIGHT: i32 = 600;

#[repr(C)]
struct ShaderConstants
{
    source_width: u32,
    source_height: u32,
    is_rgb565: u32,
    padding: u32,
}

const HLSL_SHADER_SOURCE: &[u8] = b"\
Texture2D<uint> source_texture : register(t0);
cbuffer Parameters : register(b0)
{
    uint source_width;
    uint source_height;
    uint is_rgb565;
    uint padding;
};

struct VertexOutput
{
    float4 position : SV_Position;
    float2 texture_coordinate : TEXCOORD0;
};

VertexOutput vertex_main(uint vertex_identifier : SV_VertexID)
{
    // Clockwise fullscreen triangle
    float x = (vertex_identifier == 1) ? 3.0 : -1.0;
    float y = (vertex_identifier == 2) ? -3.0 : 1.0;
    output.position = float4(x, y, 0.0, 1.0);
    output.texture_coordinate = float2((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return output;
}

float4 pixel_main(VertexOutput input) : SV_Target
{
    int x = clamp(int(input.texture_coordinate.x * float(source_width)), 0, int(source_width) - 1);
    int y = clamp(int(input.texture_coordinate.y * float(source_height)), 0, int(source_height) - 1);
    uint raw = source_texture.Load(int3(x, y, 0));

    if (is_rgb565 != 0)
    {
        float red   = float((raw >> 11) & 31) / 31.0;
        float green = float((raw >> 5)  & 63) / 63.0;
        float blue  = float( raw        & 31) / 31.0;
        return float4(red, green, blue, 1.0);
    }

    float red   = float((raw >> 10) & 31) / 31.0;
    float green = float((raw >> 5)  & 31) / 31.0;
    float blue  = float( raw        & 31) / 31.0;
    return float4(red, green, blue, 1.0);
}
";

pub struct Direct3D11Presenter
{
    window_handle: HWND,
    device: ID3D11Device,
    device_context: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain,
    render_target_view: Option<ID3D11RenderTargetView>,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    constant_buffer: ID3D11Buffer,
    source_texture: Option<ID3D11Texture2D>,
    source_shader_resource_view: Option<ID3D11ShaderResourceView>,
    source_width: u32,
    source_height: u32,
    swap_chain_width: u32,
    swap_chain_height: u32,
}

unsafe impl Send for Direct3D11Presenter {}

unsafe fn compile_hlsl_shader(entry_point: PCSTR, target_profile: PCSTR) -> Option<Vec<u8>>
{
    let mut code_blob: Option<ID3DBlob> = None;
    let mut error_blob: Option<ID3DBlob> = None;
    let compile_result = unsafe
    {
        D3DCompile(
            HLSL_SHADER_SOURCE.as_ptr().cast(),
            HLSL_SHADER_SOURCE.len(),
            s!("direct3d11_wrapper.hlsl"),
            None,
            None,
            entry_point,
            target_profile,
            0,
            0,
            &mut code_blob,
            Some(&mut error_blob),
        )
    };

    if let Err(error) = compile_result
    {
        if let Some(blob) = error_blob
        {
            let error_bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
            println!("[Direct3D11] Shader compilation failed ({}): {}", error.code(), String::from_utf8_lossy(error_bytes));
        }
        else
        {
            println!("[Direct3D11] Shader compilation failed: {}", error);
        }
        return None;
    }

    let blob = code_blob?;
    let compiled_bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }.to_vec();
    return Some(compiled_bytes);
}

impl Direct3D11Presenter
{
    pub unsafe fn create(window_handle: HWND) -> Option<Self>
    {
        let mut client_rectangle = RECT { left: 0, top: 0, right: DEFAULT_WINDOW_WIDTH, bottom: DEFAULT_WINDOW_HEIGHT };
        let _ = unsafe { GetClientRect(window_handle, &mut client_rectangle) };
        let initial_width = (client_rectangle.right - client_rectangle.left).max(1) as u32;
        let initial_height = (client_rectangle.bottom - client_rectangle.top).max(1) as u32;

        let feature_levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
        let mut swap_chain: Option<IDXGISwapChain> = None;
        let mut device: Option<ID3D11Device> = None;
        let mut device_context: Option<ID3D11DeviceContext> = None;

        let attempts = [(2u32, DXGI_SWAP_EFFECT_FLIP_DISCARD), (1u32, DXGI_SWAP_EFFECT_DISCARD)];
        let mut last_error = None;
        for (buffer_count, swap_effect) in attempts
        {
            let mut description = DXGI_SWAP_CHAIN_DESC::default();
            description.BufferDesc.Width = initial_width;
            description.BufferDesc.Height = initial_height;
            description.BufferDesc.RefreshRate = DXGI_RATIONAL { Numerator: 0, Denominator: 1 };
            description.BufferDesc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            description.SampleDesc = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
            description.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
            description.BufferCount = buffer_count;
            description.OutputWindow = window_handle;
            description.Windowed = BOOL(1);
            description.SwapEffect = swap_effect;

            match unsafe
            {
                D3D11CreateDeviceAndSwapChain(
                    None,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_FLAG(0),
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&description),
                    Some(&mut swap_chain),
                    Some(&mut device),
                    None,
                    Some(&mut device_context),
                )
            }
            {
                Ok(()) => break,
                Err(error) => last_error = Some(error),
            }
        }

        let (Some(swap_chain), Some(device), Some(device_context)) = (swap_chain, device, device_context)
        else
        {
            if let Some(error) = last_error
            {
                println!("[Direct3D11] D3D11CreateDeviceAndSwapChain failed: {}", error);
            }
            return None;
        };

        if let Ok(dxgi_device) = device.cast::<IDXGIDevice>()
        {
            if let Ok(dxgi_adapter) = unsafe { dxgi_device.GetParent::<IDXGIAdapter>() }
            {
                if let Ok(dxgi_factory) = unsafe { dxgi_adapter.GetParent::<IDXGIFactory>() }
                {
                    let _ = unsafe { dxgi_factory.MakeWindowAssociation(window_handle, DXGI_MWA_NO_WINDOW_CHANGES | DXGI_MWA_NO_ALT_ENTER) };
                }
            }
        }

        let vertex_bytecode = unsafe { compile_hlsl_shader(s!("vertex_main"), s!("vs_4_0")) }?;
        let pixel_bytecode = unsafe { compile_hlsl_shader(s!("pixel_main"), s!("ps_4_0")) }?;

        let mut vertex_shader: Option<ID3D11VertexShader> = None;
        let mut pixel_shader: Option<ID3D11PixelShader> = None;
        if unsafe { device.CreateVertexShader(&vertex_bytecode, None, Some(&mut vertex_shader)) }.is_err()
            || unsafe { device.CreatePixelShader(&pixel_bytecode, None, Some(&mut pixel_shader)) }.is_err()
        {
            return None;
        }

        let constant_buffer_description = D3D11_BUFFER_DESC
        {
            ByteWidth: std::mem::size_of::<ShaderConstants>() as u32,
            Usage: D3D11_USAGE_DYNAMIC,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut constant_buffer: Option<ID3D11Buffer> = None;
        if unsafe { device.CreateBuffer(&constant_buffer_description, None, Some(&mut constant_buffer)) }.is_err()
        {
            return None;
        }

        let mut presenter = Self
        {
            window_handle,
            device,
            device_context,
            swap_chain,
            render_target_view: None,
            vertex_shader: vertex_shader?,
            pixel_shader: pixel_shader?,
            constant_buffer: constant_buffer?,
            source_texture: None,
            source_shader_resource_view: None,
            source_width: 0,
            source_height: 0,
            swap_chain_width: initial_width,
            swap_chain_height: initial_height,
        };

        if !unsafe { presenter.create_backbuffer_view() }
        {
            return None;
        }

        return Some(presenter);
    }

    unsafe fn create_backbuffer_view(&mut self) -> bool
    {
        self.render_target_view = None;
        let Ok(backbuffer) = (unsafe { self.swap_chain.GetBuffer::<ID3D11Texture2D>(0) })
        else
        {
            return false;
        };

        let mut render_target_view: Option<ID3D11RenderTargetView> = None;
        if unsafe { self.device.CreateRenderTargetView(&backbuffer, None, Some(&mut render_target_view)) }.is_err()
        {
            return false;
        }
        self.render_target_view = render_target_view;
        return self.render_target_view.is_some();
    }

    unsafe fn ensure_source_texture(&mut self, width: u32, height: u32) -> bool
    {
        if self.source_width == width && self.source_height == height && self.source_texture.is_some()
        {
            return true;
        }

        self.source_shader_resource_view = None;
        self.source_texture = None;

        let mut texture_description = D3D11_TEXTURE2D_DESC::default();
        texture_description.Width = width;
        texture_description.Height = height;
        texture_description.MipLevels = 1;
        texture_description.ArraySize = 1;
        texture_description.Format = DXGI_FORMAT_R16_UINT;
        texture_description.SampleDesc = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
        texture_description.Usage = D3D11_USAGE_DYNAMIC;
        texture_description.BindFlags = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        texture_description.CPUAccessFlags = D3D11_CPU_ACCESS_WRITE.0 as u32;

        let mut source_texture: Option<ID3D11Texture2D> = None;
        if unsafe { self.device.CreateTexture2D(&texture_description, None, Some(&mut source_texture)) }.is_err()
        {
            return false;
        }
        let Some(texture) = source_texture
        else
        {
            return false;
        };

        let view_description = D3D11_SHADER_RESOURCE_VIEW_DESC
        {
            Format: DXGI_FORMAT_R16_UINT,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0
            {
                Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 },
            },
        };
        let mut source_view: Option<ID3D11ShaderResourceView> = None;
        if unsafe { self.device.CreateShaderResourceView(&texture, Some(&view_description), Some(&mut source_view)) }.is_err()
            || source_view.is_none()
        {
            return false;
        }

        self.source_texture = Some(texture);
        self.source_shader_resource_view = source_view;
        self.source_width = width;
        self.source_height = height;
        return true;
    }

    unsafe fn ensure_swap_chain_size(&mut self) -> bool
    {
        let mut client_rectangle = RECT::default();
        let _ = unsafe { GetClientRect(self.window_handle, &mut client_rectangle) };
        let client_width = (client_rectangle.right - client_rectangle.left).max(1) as u32;
        let client_height = (client_rectangle.bottom - client_rectangle.top).max(1) as u32;

        if client_width != self.swap_chain_width || client_height != self.swap_chain_height
        {
            self.render_target_view = None;
            if unsafe { self.swap_chain.ResizeBuffers(0, client_width, client_height, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0)) }
                .is_err()
            {
                return false;
            }
            self.swap_chain_width = client_width;
            self.swap_chain_height = client_height;
            return unsafe { self.create_backbuffer_view() };
        }

        return true;
    }

    pub unsafe fn present_pixels(&mut self, source_pixels: *const u16, source_pitch_bytes: u32, width: u32, height: u32, is_rgb565: bool) -> bool
    {
        if !unsafe { self.ensure_swap_chain_size() }
        {
            return false;
        }
        if !unsafe { self.ensure_source_texture(width, height) }
        {
            return false;
        }

        let Some(source_texture) = self.source_texture.as_ref()
        else
        {
            return false;
        };
        let Some(render_target_view) = self.render_target_view.clone()
        else
        {
            return false;
        };

        let mut mapped_texture = D3D11_MAPPED_SUBRESOURCE::default();
        if unsafe { self.device_context.Map(source_texture, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped_texture)) }.is_err()
        {
            return false;
        }
        let copy_row_bytes = (width as usize * 2)
            .min(source_pitch_bytes as usize)
            .min(mapped_texture.RowPitch as usize);
        let source_bytes = source_pixels as *const u8;
        let destination_bytes = mapped_texture.pData as *mut u8;
        for row in 0..height as usize
        {
            unsafe
            {
                std::ptr::copy_nonoverlapping(
                    source_bytes.add(row * source_pitch_bytes as usize),
                    destination_bytes.add(row * mapped_texture.RowPitch as usize),
                    copy_row_bytes,
                );
            }
        }
        unsafe { self.device_context.Unmap(source_texture, 0) };

        let mut mapped_constants = D3D11_MAPPED_SUBRESOURCE::default();
        if unsafe { self.device_context.Map(&self.constant_buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped_constants)) }.is_ok()
        {
            let constants = ShaderConstants
            {
                source_width: width,
                source_height: height,
                is_rgb565: if is_rgb565 { 1 } else { 0 },
                padding: 0,
            };
            unsafe { std::ptr::write(mapped_constants.pData as *mut ShaderConstants, constants) };
            unsafe { self.device_context.Unmap(&self.constant_buffer, 0) };
        }

        let black = [0.0f32, 0.0f32, 0.0f32, 1.0f32];
        let viewport = D3D11_VIEWPORT
        {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: self.swap_chain_width as f32,
            Height: self.swap_chain_height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let render_targets = [Some(render_target_view.clone())];
        let shader_resources = [self.source_shader_resource_view.clone()];
        let constant_buffers = [Some(self.constant_buffer.clone())];

        unsafe
        {
            self.device_context.ClearRenderTargetView(&render_target_view, &black);
            self.device_context.OMSetRenderTargets(Some(&render_targets), None);
            self.device_context.RSSetViewports(Some(&[viewport]));
            self.device_context.IASetInputLayout(None);
            self.device_context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            self.device_context.VSSetShader(&self.vertex_shader, None);
            self.device_context.PSSetShader(&self.pixel_shader, None);
            self.device_context.PSSetShaderResources(0, Some(&shader_resources));
            self.device_context.PSSetConstantBuffers(0, Some(&constant_buffers));
            self.device_context.Draw(3, 0);
        }

        return unsafe { self.swap_chain.Present(1, DXGI_PRESENT(0)) }.is_ok();
    }
}

impl Drop for Direct3D11Presenter
{
    fn drop(&mut self)
    {
        let _ = unsafe { self.swap_chain.SetFullscreenState(false, None) };
    }
}