// The background of the theme "rain": Rain on a window, with a city behind it.

float hash(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

// Where, how large, and which color
const vec4 LIGHTS[44] = vec4[44](
    vec4(0.443, 0.553, 0.105, 0.47), vec4(0.530, 0.569, 0.061, 0.51), vec4(0.621, 0.684, 0.056, 0.30),
    vec4(0.680, 0.693, 0.092, 0.04), vec4(0.809, 0.780, 0.089, 0.62), vec4(0.853, 0.248, 0.082, 0.06),
    vec4(0.940, 0.375, 0.052, 0.46), vec4(1.037, 0.712, 0.081, 0.64), vec4(1.125, 0.611, 0.077, 0.28),
    vec4(1.235, 0.798, 0.100, 0.71), vec4(1.286, 0.369, 0.067, 0.07), vec4(1.942, 0.170, 0.089, 0.39),
    vec4(2.441, 0.588, 0.030, 0.21), vec4(2.317, 0.216, 0.099, 0.40), vec4(0.140, 0.347, 0.084, 0.27),
    vec4(0.177, 0.133, 0.097, 0.76), vec4(0.257, 0.096, 0.037, 0.06), vec4(2.022, 0.074, 0.069, 0.45),
    vec4(0.446, 0.452, 0.039, 0.64), vec4(0.253, 0.183, 0.045, 0.27), vec4(2.474, 0.534, 0.051, 0.88),
    vec4(0.498, 0.167, 0.090, 0.64), vec4(0.211, 0.784, 0.045, 0.26), vec4(1.959, 0.131, 0.051, 0.07),
    vec4(0.184, 0.305, 0.047, 0.60), vec4(0.916, 0.204, 0.097, 0.48), vec4(1.444, 0.613, 0.043, 0.15),
    vec4(2.312, 0.552, 0.047, 0.19), vec4(1.873, 0.713, 0.044, 0.95), vec4(2.244, 0.323, 0.060, 0.10),
    vec4(0.051, 0.745, 0.047, 0.70), vec4(0.618, 0.559, 0.072, 0.29), vec4(0.406, 0.439, 0.035, 0.23),
    vec4(1.404, 0.595, 0.073, 0.28), vec4(2.335, 0.081, 0.031, 0.27), vec4(1.109, 0.053, 0.042, 0.37),
    vec4(1.438, 0.063, 0.055, 0.89), vec4(2.499, 0.374, 0.078, 0.58), vec4(0.315, 0.051, 0.031, 0.91),
    vec4(1.773, 0.745, 0.031, 0.64), vec4(1.204, 0.450, 0.052, 1.00), vec4(0.146, 0.274, 0.082, 0.90),
    vec4(1.866, 0.421, 0.086, 0.92), vec4(0.865, 0.402, 0.093, 0.87));
vec3 city(vec2 at) {
    vec3 c = mix(vec3(0.030, 0.040, 0.080), vec3(0.012, 0.016, 0.036), smoothstep(0.1, 0.9, at.y));
    c += vec3(0.16, 0.08, 0.05) * exp(-abs(at.y - 0.28) * 5.0);
    for (int i = 0; i < 44; i++) {
        vec4 l = LIGHTS[i];
        float d = distance(at, l.xy), size = l.z, kind = l.w;
        if (d > size) continue;
        vec3 light = kind < 0.5 ? vec3(1.0, 0.60, 0.26) : kind < 0.75 ? vec3(0.98, 0.25, 0.28) : vec3(0.35, 0.65, 1.0);
        c += light * smoothstep(size, size * 0.88, d) * (0.27 + 0.18 * smoothstep(0.5, 1.0, d / size)) * (0.8 + 0.2 * sin(iTime * 0.5 + float(i) * 4.0));
    }
    return c;
}
// How the light is bent, and whether there is a drop
vec3 drops(vec2 at, float columns, float speed) {
    float column = floor(at.x * columns);
    float x = fract(at.x * columns) - 0.5 - 0.5 * (hash(vec2(column, 4.0)) - 0.5);
    float far = 1.3 + hash(vec2(column, 5.0));
    float fall = iTime * speed * (0.5 + hash(vec2(column, 2.0))) + 9.0 * hash(vec2(column, 6.0));
    fall += 0.05 * sin(fall * 9.0);  // They hold on, and slip
    float y = (fract((at.y + fall) / far) - 0.2) * far;
    float size = 0.10 + 0.09 * hash(vec2(column, 8.0));
    vec2 d = vec2(x, y * columns * (y > 0.0 ? 0.72 : 1.0));
    float drop = smoothstep(size, size * 0.75, length(d));
    // What it leaves behind: beads that dry up
    float bead = floor(at.y * columns * 4.5), left = smoothstep(0.55, 0.05, y) * step(size / columns, y);
    float small = size * 0.42 * left * hash(vec2(column, bead));
    vec2 e = vec2(x + 0.05 * (hash(vec2(bead, column)) - 0.5), (fract(at.y * columns * 4.5) - 0.5) / 4.5);
    float beads = small > 0.012 ? smoothstep(small, small * 0.6, length(e)) : 0.0;
    return vec3(d * drop * 0.9 + e * beads * 2.0, max(drop, beads));
}
vec3 still(vec2 at) {
    vec2 p = at * 46.0, cell = floor(p);
    float life = fract(iTime * 0.05 * (0.5 + hash(cell)) + hash(cell + 8.0));
    vec2 d = fract(p) - 0.5 - 0.5 * (vec2(hash(cell + 1.0), hash(cell + 2.0)) - 0.5);
    float size = 0.24 * pow(hash(cell + 5.0), 2.0) * smoothstep(0.0, 0.1, life) * smoothstep(1.0, 0.7, life);
    if (size < 0.03) return vec3(0);
    float drop = smoothstep(size, size * 0.6, length(d));
    return vec3(d * drop * 2.0, drop);
}
void mainImage(out vec4 color, in vec2 pixel) {
    // The same in the middle of a display of any shape
    vec2 at = (pixel - vec2(0.5 * iResolution.x, 0.0)) / iResolution.y + vec2(0.8889, 0.0);
    vec3 a = drops(at, 9.0, 0.07), b = drops(at + 3.3, 17.0, 0.05), s = still(at);
    vec2 bend = a.xy + b.xy * 0.7 + s.xy * 0.6;
    float wet = max(max(a.z, b.z), s.z);
    vec3 c = city(at - bend * 0.9) * (1.0 + 0.7 * wet) + vec3(0.016, 0.020, 0.030) * wet;
    c += 0.8 * wet * max(bend.y, 0.0) * vec3(0.7, 0.85, 1.0);
    c = pow(c, vec3(0.88));
    color = vec4(c + (hash(pixel) - 0.5) / 255.0, 1.0);
}
