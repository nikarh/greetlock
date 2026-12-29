// The background of the theme "orbit": The sun comes up behind a planet.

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
float fbm(vec2 p) {
    float sum = 0.0, size = 0.5;
    for (int i = 0; i < 4; i++) { sum += size * noise(p); p = p * 2.03 + 17.1; size *= 0.5; }
    return sum;
}

void mainImage(out vec4 color, in vec2 pixel) {
    vec2 at = (pixel - vec2(0.5 * iResolution.x, 0.0)) / iResolution.y;
    const float size = 1.55;
    vec2 middle = vec2(0.0, 0.40 - size);
    vec2 out_ = at - middle;
    float d = length(out_) - size, along = atan(out_.x, out_.y);
    float sun_at = 0.13 + 0.035 * sin(iTime * 0.07);
    float toward = exp(-pow(abs(along - sun_at) * 3.6, 1.5));
    vec3 c = vec3(0.004, 0.006, 0.014);
    // Both within a pixel of the horizon, and then something of each
    float edge = 1.0 / iResolution.y, ground_part = smoothstep(edge, -edge, d);
    float above = max(d, 0.0), below = min(d, 0.0);
    float depth = sqrt(max(1.0 - pow(1.0 + below / size, 2.0), 0.0));
    vec2 ground = vec2(along * 5.0, depth * 4.0) + vec2(iTime * 0.012, 0.0);
    vec2 street = ground * 130.0, wide = max(fwidth(street), 1e-4);
    vec3 sky = c;
    if (d > -edge) {
        vec2 q = at + iTime * vec2(0.0010, 0.0);
        vec2 cell = floor(q * 75.0);
        float r = hash(cell);
        vec2 off = 0.6 * (vec2(hash(cell + 2.0), hash(cell + 5.0)) - 0.5);
        c += step(0.90, r) * smoothstep(0.05 + 0.09 * hash(cell + 9.0), 0.0, length(fract(q * 75.0) - 0.5 - off)) * (0.35 + 0.65 * hash(cell + 4.0)) * vec3(0.8, 0.88, 1.0) * smoothstep(0.0, 0.2, above);
        c += vec3(0.16, 0.42, 1.0) * exp(-above * 34.0) * (0.10 + 1.1 * toward);
        c += vec3(0.35, 0.60, 1.0) * exp(-above * 130.0) * (0.25 + 1.3 * toward);
    }
    sky = c;
    if (d < edge) {
        float cloud = smoothstep(0.42, 0.78, fbm(ground * vec2(1.6, 2.4) + fbm(ground * 1.2)));
        float day = toward * exp(below * 7.0);
        c = vec3(0.006, 0.014, 0.034) + mix(vec3(0.03, 0.13, 0.32), vec3(0.62, 0.74, 0.92), cloud) * day * 0.95;
        c += vec3(0.20, 0.46, 1.0) * exp(below * 42.0) * (0.10 + 0.9 * toward);
        // Round lamps, and as bright on the whole where they are smaller than a pixel
        vec2 block = floor(street);
        vec2 aside = (fract(street) - 0.5 - 0.60 * (vec2(hash(block + 3.0), hash(block + 6.0)) - 0.5)) / max(vec2(0.30), wide);
        float lamp = exp(-dot(aside, aside) * 2.0) * min(0.30 / wide.x, 1.0) * min(0.30 / wide.y, 1.0);
        // More of them in the middle of a town than at its end
        float people = smoothstep(0.52, 0.92, 0.62 * noise(ground * 9.0) + 0.38 * noise(ground * 34.0 + 3.0));
        float town = step(1.0 - 0.75 * people, hash(block)) * (0.25 + 1.1 * pow(hash(block + 1.0), 2.0)) * lamp;
        c += vec3(1.0, 0.62, 0.25) * town * 5.0 * (1.0 - cloud) * (1.0 - smoothstep(0.02, 0.3, day)) * smoothstep(0.0, 0.12, -below);
    }
    c = mix(sky, c, ground_part);
    vec2 sun = middle + (size + 0.004) * vec2(sin(sun_at), cos(sun_at));
    float s = distance(at, sun);
    c += vec3(1.0, 0.86, 0.66) * (0.016 / (s * s * 9.0 + 0.012)) * mix(1.0, 0.45, ground_part) * smoothstep(0.75, 0.0, s);
    c = 1.0 - exp(-c * 1.35);
    color = vec4(c + (hash(pixel) - 0.5) / 255.0, 1.0);
}
