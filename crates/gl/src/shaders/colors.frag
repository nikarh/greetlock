// The same as `Pixels::gradient`

// In OkLab
uniform vec4 gradient[8];
uniform int stops;
uniform vec2 direction;
// The place and the size, in parts of the width and height, and the color
uniform vec4 places[GLOWS];
uniform vec4 lights[GLOWS];
uniform int count;
// Of the height, in parts of the width
uniform float high;

in vec2 place;
out vec4 result;

float gamma(float x) {
    x = clamp(x, 0.0, 1.0);
    return x >= 0.0031308 ? 1.055 * pow(x, 1.0 / 2.4) - 0.055 : 12.92 * x;
}

vec3 from_oklab(vec3 lab) {
    float l = lab.x + 0.3963377774 * lab.y + 0.2158037573 * lab.z;
    float m = lab.x - 0.1055613458 * lab.y - 0.0638541728 * lab.z;
    float s = lab.x - 0.0894841775 * lab.y - 1.2914855480 * lab.z;
    l = l * l * l;
    m = m * m * m;
    s = s * s * s;
    return vec3(gamma(4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s),
                gamma(-1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s),
                gamma(-0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s));
}

// In an order that the eye doesn't find, so that there are no stripes where a color is only a bit different from the next
const float off[16] = float[16](
    0.0, 8.0, 2.0, 10.0,
    12.0, 4.0, 14.0, 6.0,
    3.0, 11.0, 1.0, 9.0,
    15.0, 7.0, 13.0, 5.0);

void main() {
    float at = clamp(dot(place - 0.5, direction) + 0.5, 0.0, 1.0) * float(stops - 1);
    int index = int(at);
    vec3 color = mix(gradient[index], gradient[min(index + 1, stops - 1)], fract(at)).rgb;
    for (int i = 0; i < count; i++) {
        vec2 from = (place - places[i].xy) * vec2(1.0, high);
        float distance = length(from) / places[i].z;
        float inside = max(1.0 - distance * distance, 0.0);
        color = mix(color, lights[i].rgb, inside * inside * lights[i].a);
    }
    ivec2 pixel = ivec2(gl_FragCoord.xy) & 3;
    float more = (off[pixel.y * 4 + pixel.x] + 0.5) / 16.0;
    result = vec4(floor(from_oklab(color) * 255.0 + more) / 255.0, 1.0);
}
