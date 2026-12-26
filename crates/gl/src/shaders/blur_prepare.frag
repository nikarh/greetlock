// From hyprlock (BSD 3-Clause, see LICENSE-hyprlock), for OpenGL ES 3

uniform sampler2D image;
uniform float contrast;
uniform float brightness;

in vec2 place;
out vec4 result;

float gain(float x, float k) {
    float a = 0.5 * pow(2.0 * ((x < 0.5) ? x : 1.0 - x), k);
    return (x < 0.5) ? a : 1.0 - a;
}

void main() {
    result = texture(image, place);
    if (contrast != 1.0)
        result.rgb = vec3(gain(result.r, contrast), gain(result.g, contrast), gain(result.b, contrast));
    if (brightness > 1.0)
        result.rgb *= brightness;
}
