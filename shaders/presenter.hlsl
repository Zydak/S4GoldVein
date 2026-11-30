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
