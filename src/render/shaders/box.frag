uniform vec2 half_size;
uniform float radius;
// Premultiplied
uniform vec4 color;
uniform float border;
// In OkLab
uniform vec4 gradient[8];
uniform int stops;
uniform vec2 direction;
// More than 0: a shadow
uniform float softness;

in vec2 from_center;
in vec2 place;
out vec4 result;

float gamma(float x) {
    x = clamp(x, 0.0, 1.0);
    return x >= 0.0031308 ? 1.055 * pow(x, 1.0 / 2.4) - 0.055 : 12.92 * x;
}

vec4 premultiplied_from_oklab(vec4 lab) {
    float l = lab.x + 0.3963377774 * lab.y + 0.2158037573 * lab.z;
    float m = lab.x - 0.1055613458 * lab.y - 0.0638541728 * lab.z;
    float s = lab.x - 0.0894841775 * lab.y - 1.2914855480 * lab.z;
    l = l * l * l;
    m = m * m * m;
    s = s * s * s;
    return vec4(gamma(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
                gamma(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
                gamma(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s), 1.0) * lab.w;
}

vec4 border_color() {
    float at = clamp(dot(place - 0.5, direction) + 0.5, 0.0, 1.0) * float(stops - 1);
    int index = int(at);
    return premultiplied_from_oklab(mix(gradient[index], gradient[min(index + 1, stops - 1)], fract(at)));
}

void main() {
    vec2 q = abs(from_center) - half_size + radius;
    float distance = min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - radius;
    if (softness > 0.0) {
        result = color * (1.0 - smoothstep(-softness, softness, distance));
        return;
    }
    float outer = clamp(0.5 - distance, 0.0, 1.0);
    if (border <= 0.0) {
        result = color * outer;
        return;
    }
    float inner = clamp(0.5 - distance - border, 0.0, 1.0);
    result = color * inner + border_color() * (outer - inner);
}
