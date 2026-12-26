// From hyprlock (BSD 3-Clause, see LICENSE-hyprlock), for OpenGL ES 3

uniform sampler2D image;
uniform float noise;
uniform float brightness;

in vec2 place;
out vec4 result;

float hash(vec2 p) {
    return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453);
}

void main() {
    result = texture(image, place);
    result.rgb += (hash(place) - 0.5) * noise;
    if (brightness < 1.0)
        result.rgb *= brightness;
}
