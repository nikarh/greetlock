// From hyprlock (BSD 3-Clause, see LICENSE-hyprlock), for OpenGL ES 3

uniform sampler2D image;
uniform float size;
uniform vec2 half_pixel;

in vec2 place;
out vec4 result;

void main() {
    vec2 uv = place / 2.0;
    vec4 sum = texture(image, uv + vec2(-half_pixel.x * 2.0, 0.0) * size);
    sum += texture(image, uv + vec2(-half_pixel.x, half_pixel.y) * size) * 2.0;
    sum += texture(image, uv + vec2(0.0, half_pixel.y * 2.0) * size);
    sum += texture(image, uv + vec2(half_pixel.x, half_pixel.y) * size) * 2.0;
    sum += texture(image, uv + vec2(half_pixel.x * 2.0, 0.0) * size);
    sum += texture(image, uv + vec2(half_pixel.x, -half_pixel.y) * size) * 2.0;
    sum += texture(image, uv + vec2(0.0, -half_pixel.y * 2.0) * size);
    sum += texture(image, uv + vec2(-half_pixel.x, -half_pixel.y) * size) * 2.0;
    result = sum / 12.0;
}
