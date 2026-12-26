uniform sampler2D image;
uniform float opacity;
uniform vec2 half_size;
uniform float radius;

in vec2 from_center;
in vec2 place;
out vec4 result;

void main() {
    result = texture(image, place) * opacity;
    if (radius > 0.0) {
        vec2 q = abs(from_center) - half_size + radius;
        float distance = min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - radius;
        result *= clamp(0.5 - distance, 0.0, 1.0);
    }
}
