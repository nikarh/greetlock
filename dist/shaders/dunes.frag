// The background of the theme "dunes": Dunes in the last light. The near ones pass faster.

float hash(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

float dune(float x, float seed) {
    float i = floor(x), f = fract(x);
    float a = hash(vec2(i, seed)), b = hash(vec2(i + 1.0, seed));
    f = f * f * f * (f * (f * 6.0 - 15.0) + 10.0);
    return mix(a, b, f);
}
void mainImage(out vec4 color, in vec2 pixel) {
    vec2 at = pixel / iResolution.y;
    float wide = iResolution.x / iResolution.y;
    vec3 c = mix(vec3(1.0, 0.80, 0.60), vec3(0.96, 0.60, 0.50), smoothstep(0.42, 0.72, at.y));
    c = mix(c, vec3(0.56, 0.42, 0.60), smoothstep(0.62, 1.08, at.y));
    float d = distance(at, vec2(wide * 0.30, 0.60));
    c += vec3(0.30, 0.17, 0.05) * exp(-d * 4.5);
    c = mix(c, vec3(1.0, 0.95, 0.84), smoothstep(0.0775, 0.0755, d));
    // From the front: what a dune covers isn't worked out
    vec3 front = vec3(0);
    float left = 1.0, edge = 1.0 / iResolution.y;
    for (int i = 4; i >= 0 && left > 0.0; i--) {
        float n = float(i), high = 0.12 + 0.012 * n;
        if (at.y > 0.525 - 0.105 * n + high + edge) continue;
        float x = at.x * (2.6 - 0.36 * n) + iTime * (0.006 + 0.007 * n) + n * 11.0;
        float below = 0.50 - 0.105 * n + high * dune(x, n) + 0.025 * dune(x * 2.7, n + 9.0) - at.y;
        float covers = smoothstep(-edge, edge, below);
        if (covers <= 0.0) continue;
        float slope = high * (dune(x + 0.02, n) - dune(x - 0.02, n)) / 0.04;
        vec3 lit = mix(vec3(0.93, 0.56, 0.42), vec3(0.42, 0.17, 0.25), n / 4.0);
        vec3 shade = mix(vec3(0.76, 0.42, 0.42), vec3(0.20, 0.08, 0.17), n / 4.0);
        float ripple = 0.5 + 0.5 * sin((at.y + 0.02 * dune(x * 3.0, 5.0)) * 330.0 / (1.0 + 0.5 * n) + 6.0 * dune(x * 2.0, 3.0));
        vec3 sand = mix(shade, lit, smoothstep(-0.10, 0.16, 0.05 - slope));
        sand = mix(sand, shade * 0.86, smoothstep(0.0, 0.26, below)) + 0.014 * ripple * smoothstep(0.02, 0.10, below);
        front += sand * covers * left;
        left *= 1.0 - covers;
    }
    c = front + c * left;
    color = vec4(c + (hash(pixel) - 0.5) / 255.0, 1.0);
}
