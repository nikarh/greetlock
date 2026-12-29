// The background of the theme "lagoon": Sunlight on the sand under shallow water.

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

float net(vec2 p, float t) {
    float near = 9.0, next = 9.0;
    vec2 i = floor(p), f = fract(p);
    for (int y = -1; y <= 1; y++) for (int x = -1; x <= 1; x++) {
        vec2 g = vec2(x, y);
        vec2 r = vec2(hash(i + g), hash(i + g + 31.7));
        vec2 d = g + 0.5 + 0.42 * sin(t + 6.2831 * r) - f;
        float q = dot(d, d);
        if (q < near) { next = near; near = q; } else if (q < next) next = q;
    }
    return sqrt(next) - sqrt(near);
}
void mainImage(out vec4 color, in vec2 pixel) {
    // The same in the middle of a display of any shape
    vec2 at = (pixel - vec2(0.5 * iResolution.x, 0.0)) / iResolution.y + vec2(0.8889, 0.0);
    float t = iTime * 0.55;
    vec2 p = at * 4.2 + 0.35 * vec2(noise(at * 3.0 + t * 0.3), noise(at * 3.0 + 7.0 - t * 0.3));
    float a = exp(-net(p + t * 0.10, t) * 8.0), b = exp(-net(p * 1.55 - t * 0.08 + 5.0, t * 1.2) * 7.0);
    float light = a * 0.55 + b * 0.30 + a * b * 0.9;
    float deep = smoothstep(0.0, 1.0, at.y * 0.75 + 0.35 * noise(at * 1.4 + t * 0.05));
    vec3 c = mix(vec3(0.02, 0.36, 0.45), vec3(0.006, 0.17, 0.32), deep);
    c += vec3(0.45, 1.0, 0.92) * light * mix(0.27, 0.15, deep);
    color = vec4(c + (hash(pixel) - 0.5) / 255.0, 1.0);
}
