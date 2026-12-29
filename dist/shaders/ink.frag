// The background of the theme "ink": Mountains in the mist, painted with ink on paper.

float hash(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}
float noise(vec2 p) {
    vec2 i = floor(p), f = fract(p);
    f = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash(i), hash(i + vec2(1, 0)), f.x), mix(hash(i + vec2(0, 1)), hash(i + vec2(1, 1)), f.x), f.y);
}

// Of a whole `y`, where only one row counts
float along(float x, float y) {
    float i = floor(x), f = fract(x);
    f = f * f * (3.0 - 2.0 * f);
    return mix(hash(vec2(i, y)), hash(vec2(i + 1.0, y)), f);
}
// Never more than 1
float ridge(float x, float seed) {
    float sum = 0.0, size = 0.55;
    for (int i = 0; i < 5; i++) {
        sum += size * (1.0 - abs(2.0 * along(x, seed) - 1.0));
        x = x * 2.1 + 5.3; size *= 0.46;
    }
    return sum;
}
void mainImage(out vec4 color, in vec2 pixel) {
    vec2 at = pixel / iResolution.y;
    float wide = iResolution.x / iResolution.y;
    vec3 c = vec3(0.945, 0.925, 0.880) - 0.018 * noise(at * vec2(300.0, 200.0)) - 0.022 * noise(at * 3.0);
    float sun = distance(at, vec2(wide * 0.74, 0.70)), edge = 1.5 / iResolution.y;
    c = mix(c, vec3(0.80, 0.21, 0.15), smoothstep(0.0920 + edge, 0.0920 - edge, sun) * 0.96);
    float grow = mix(0.35, 1.0, smoothstep(0.10 * wide, 0.85 * wide, at.x));
    for (int i = 0; i < 5; i++) {
        float n = float(i), base = 0.44 - 0.095 * n, high = (0.30 - 0.035 * n) * grow;
        if (at.y > base + high * 1.02) continue;
        float below = base + high * ridge(at.x * (1.3 + 0.35 * n) + n * 7.7, n * 3.0 + 1.0) - at.y;
        if (below <= 0.0) continue;
        vec2 drift = vec2(at.x * 1.7 - iTime * (0.018 + 0.006 * n), at.y * 4.0 + n * 9.0 + iTime * 0.012);
        float mist = 0.62 * noise(drift) + 0.32 * noise(drift * 2.3 + 17.1);
        float body = exp(-below * (7.0 - 0.6 * n)) * (0.55 + 0.75 * mist);
        float ink = smoothstep(0.0, edge, below) * min(body, 1.0) * (0.30 + 0.145 * n);
        c = mix(c, mix(vec3(0.42, 0.49, 0.54), vec3(0.10, 0.13, 0.17), n / 4.0), ink);
    }
    color = vec4(c + (hash(pixel) - 0.5) / 255.0, 1.0);
}
