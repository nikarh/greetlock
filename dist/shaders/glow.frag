// The background of the theme "faces", with its lights drifting around. It starts as the still picture.

vec3 oklab(vec3 c) {
    c = mix(c / 12.92, pow((c + 0.055) / 1.055, vec3(2.4)), step(0.04045, c));
    vec3 lms = pow(mat3(0.4122214708, 0.2119034982, 0.0883024619,
                        0.5363325363, 0.6806995451, 0.2817188376,
                        0.0514459929, 0.1073969566, 0.6299787005) * c, vec3(1.0 / 3.0));
    return mat3(0.2104542553, 1.9779984951, 0.0259040371,
                0.7936177850, -2.4285922050, 0.7827717662,
                -0.0040720468, 0.4505937099, -0.8086757660) * lms;
}

vec3 srgb(vec3 lab) {
    vec3 lms = mat3(1.0, 1.0, 1.0,
                    0.3963377774, -0.1055613458, -0.0894841775,
                    0.2158037573, -0.0638541728, -1.2914855480) * lab;
    vec3 c = clamp(mat3(4.0767416621, -1.2684380046, -0.0041960863,
                        -3.3077115913, 2.6097574011, -0.7034186147,
                        0.2309699292, -0.3413193965, 1.7076147010) * (lms * lms * lms), 0.0, 1.0);
    return mix(12.92 * c, 1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, step(0.0031308, c));
}

// How far it is from where it started. Each has its own way, so that it doesn't repeat
vec2 drift(vec2 speed, vec2 start) {
    return sin(iTime * speed + start) - sin(start);
}

vec3 light(vec3 color, vec2 at, vec2 middle, float size, vec4 glow) {
    vec2 away = (at - middle) * vec2(1.0, iResolution.y / iResolution.x) / size;
    float inside = max(1.0 - dot(away, away), 0.0);
    return mix(color, oklab(glow.rgb), inside * inside * glow.a);
}

// Hides the steps between colors
float dither(ivec2 at) {
    const float off[16] = float[16](0.0, 8.0, 2.0, 10.0, 12.0, 4.0, 14.0, 6.0, 3.0, 11.0, 1.0, 9.0, 15.0, 7.0, 13.0, 5.0);
    return (off[(at.y & 3) * 4 + (at.x & 3)] + 0.5) / 16.0 - 0.5;
}

void mainImage(out vec4 color, in vec2 pixel) {
    vec2 at = vec2(pixel.x, iResolution.y - pixel.y) / iResolution.xy;
    vec2 along = vec2(0.5, 0.8660254);
    float position = clamp(dot(at - 0.5, along) / (along.x + along.y) + 0.5, 0.0, 1.0) * 2.0;
    vec3 lab = mix(oklab(vec3(16.0, 24.0, 74.0) / 255.0), oklab(vec3(35.0, 26.0, 99.0) / 255.0), min(position, 1.0));
    lab = mix(lab, oklab(vec3(58.0, 29.0, 102.0) / 255.0), max(position - 1.0, 0.0));

    lab = light(lab, at, vec2(0.00, 0.00) + drift(vec2(0.11, 0.07), vec2(4.9, 4.4)) * vec2(0.22, 0.20), 0.60, vec4(37.0, 99.0, 235.0, 179.0) / 255.0);
    lab = light(lab, at, vec2(1.00, 0.10) + drift(vec2(0.08, 0.13), vec2(1.3, 5.2)) * vec2(0.25, 0.18), 0.55, vec4(124.0, 58.0, 237.0, 153.0) / 255.0);
    lab = light(lab, at, vec2(1.00, 1.05) + drift(vec2(0.09, 0.06), vec2(1.8, 1.1)) * vec2(0.14, 0.12), 0.75, vec4(224.0, 80.0, 140.0, 230.0) / 255.0);
    lab = light(lab, at, vec2(1.04, 1.12) + drift(vec2(0.12, 0.10), vec2(1.5, 1.7)) * vec2(0.09, 0.08), 0.38, vec4(255.0, 165.0, 107.0, 230.0) / 255.0);
    lab = light(lab, at, vec2(0.00, 1.10) + drift(vec2(0.07, 0.12), vec2(4.6, 1.4)) * vec2(0.26, 0.18), 0.45, vec4(67.0, 56.0, 202.0, 153.0) / 255.0);
    color = vec4(srgb(lab) + dither(ivec2(pixel)) / 255.0, 1.0);
}
