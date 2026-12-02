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
    // Clockwise fullscreen triangle so default backface culling keeps it visible.
    VertexOutput output;
    float x = (vertex_identifier == 1) ? 3.0 : -1.0;
    float y = (vertex_identifier == 2) ? -3.0 : 1.0;
    output.position = float4(x, y, 0.0, 1.0);
    output.texture_coordinate = float2((x + 1.0) * 0.5, (1.0 - y) * 0.5);
    return output;
}

float3 decode_texel(int2 coord)
{
    int2 clamped = clamp(coord, int2(0, 0), int2(int(source_width) - 1, int(source_height) - 1));
    uint raw = source_texture.Load(int3(clamped, 0));

    if (is_rgb565 != 0)
    {
        float red   = float((raw >> 11) & 31) / 31.0;
        float green = float((raw >> 5)  & 63) / 63.0;
        float blue  = float( raw        & 31) / 31.0;
        return float3(red, green, blue);
    }

    float red   = float((raw >> 10) & 31) / 31.0;
    float green = float((raw >> 5)  & 31) / 31.0;
    float blue  = float( raw        & 31) / 31.0;
    return float3(red, green, blue);
}

float4 pixel_main(VertexOutput input) : SV_Target
{
    float2 tex_size = float2(float(source_width), float(source_height));
    float2 pos = input.texture_coordinate * tex_size;

    // Approximate source texels covered per output pixel (use max of directional derivatives for stability).
    float2 d_x = abs(ddx(pos));
    float2 d_y = abs(ddy(pos));
    float2 footprint = max(float2(d_x.x + d_y.x, d_x.y + d_y.y), float2(1e-5, 1e-5));

    // Exact 1:1 native pixel mapping: zero filtering loss.
    if (abs(footprint.x - 1.0) < 0.002 && abs(footprint.y - 1.0) < 0.002)
    {
        return float4(decode_texel(int2(floor(pos))), 1.0);
    }

    // Downscaling (2K/4K -> 1080p): area box filter across the source texels
    // so thin 1px UI text strokes and edges are averaged cleanly instead of dropped.
    if (footprint.x > 1.002 || footprint.y > 1.002)
    {
        float2 min_box = pos - 0.5 * footprint;
        float2 max_box = pos + 0.5 * footprint;

        int x0 = int(floor(min_box.x));
        int y0 = int(floor(min_box.y));
        int x1 = int(floor(max_box.x - 1e-4));
        int y1 = int(floor(max_box.y - 1e-4));

        float3 accum = float3(0.0, 0.0, 0.0);
        float weight_sum = 0.0;

        for (int j = 0; j < 8; ++j)
        {
            int iy = y0 + j;
            if (iy > y1)
                break;

            float wy = max(0.0, min(max_box.y, float(iy + 1)) - max(min_box.y, float(iy)));

            for (int i = 0; i < 8; ++i)
            {
                int ix = x0 + i;
                if (ix > x1)
                    break;

                float wx = max(0.0, min(max_box.x, float(ix + 1)) - max(min_box.x, float(ix)));
                float w = wx * wy;
                accum += decode_texel(int2(ix, iy)) * w;
                weight_sum += w;
            }
        }

        float3 color = (weight_sum > 0.0) ? (accum / weight_sum) : decode_texel(int2(floor(pos)));
        return float4(color, 1.0);
    }

    // Upscaling (800x600 menu or 720p -> 1080p/1440p): sharp bilinear keeps texel interiors crisp
    // while anti aliasing texel borders over 1 output pixel to prevent uneven pixel widths without blur.
    float2 tc = pos - 0.5;
    int2 base_coord = int2(floor(tc));
    float2 f = tc - float2(base_coord);
    float2 w = saturate((f - 0.5) / footprint + 0.5);

    float3 c00 = decode_texel(base_coord + int2(0, 0));
    float3 c10 = decode_texel(base_coord + int2(1, 0));
    float3 c01 = decode_texel(base_coord + int2(0, 1));
    float3 c11 = decode_texel(base_coord + int2(1, 1));

    float3 top = lerp(c00, c10, w.x);
    float3 bot = lerp(c01, c11, w.x);
    return float4(lerp(top, bot, w.y), 1.0);
}
