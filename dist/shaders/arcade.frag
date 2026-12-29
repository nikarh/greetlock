// The background of the theme "arcade": The sun of an evening in 1986, over a grid that comes closer.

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

void mainImage(out vec4 color, in vec2 pixel) {
    vec2 at = (pixel - vec2(0.5 * iResolution.x, 0.0)) / iResolution.y;
    const float horizon = 0.36;
    float px = 1.0 / iResolution.y;
    vec3 c;
    if (at.y > horizon) {
        float up = (at.y - horizon) / (1.0 - horizon);
        c = mix(vec3(0.72, 0.13, 0.48), vec3(0.17, 0.04, 0.31), smoothstep(0.0, 0.42, up));
        c = mix(c, vec3(0.035, 0.015, 0.11), smoothstep(0.3, 1.0, up));
        vec2 cell = floor(at * 60.0);
        float star = step(0.955, hash(cell)) * smoothstep(0.16, 0.0, length(fract(at * 60.0) - 0.5));
        c += star * smoothstep(0.25, 0.7, up) * (0.6 + 0.4 * sin(iTime * (0.5 + 2.0 * hash(cell + 2.0)) + 30.0 * hash(cell + 5.0)));
        vec2 s = at - vec2(0.0, horizon + 0.105);
        float d = length(s);
        c += vec3(0.95, 0.20, 0.45) * 0.42 * exp(-max(d - 0.175, 0.0) * 7.0);
        float low = (0.08 - s.y) / 0.25;
        float gap = low > 0.0 ? smoothstep(-0.03, 0.03, sin((s.y + iTime * 0.006) * 200.0) + 1.05 - 1.5 * low) : 1.0;
        float sun = smoothstep(0.175 + px, 0.175 - px, d) * gap;
        c = mix(c, mix(vec3(1.0, 0.20, 0.52), vec3(1.0, 0.83, 0.36), smoothstep(-0.16, 0.19, s.y)), sun);
        float hill = horizon + 0.075 * noise(vec2(at.x * 7.0, 1.0)) * smoothstep(0.18, 0.75, abs(at.x)) + 0.05 * noise(vec2(at.x * 19.0, 4.0)) * smoothstep(0.2, 0.9, abs(at.x));
        c = mix(c, vec3(0.075, 0.02, 0.15), smoothstep(px, -px, at.y - hill));
    } else {
        float depth = 0.16 / (horizon - at.y + 0.004);
        vec2 g = vec2(at.x * depth * 5.0, depth * 2.6 + iTime * 0.55);
        vec2 w = vec2(depth * 5.0, depth * depth * 2.6 / 0.16) * px;
        vec2 l = abs(fract(g - 0.5) - 0.5);
        vec2 line = smoothstep(w * 1.6 + 0.012, vec2(0.0), l) * clamp(0.5 / (w + 0.2), 0.0, 1.0);
        vec2 glow = exp(-l * 9.0) * 0.22;
        float far = exp(-depth * 0.10);
        c = mix(vec3(0.40, 0.06, 0.36), vec3(0.055, 0.012, 0.13), smoothstep(0.0, 0.16, horizon - at.y));
        c += vec3(0.98, 0.22, 0.78) * (max(line.x, line.y) * 0.85 + glow.x + glow.y) * far;
    }
    color = vec4(c + (hash(pixel) - 0.5) / 255.0, 1.0);
}
