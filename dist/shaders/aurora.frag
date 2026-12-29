// An aurora over a mountain lake. Everything is dark where the clock and the name are.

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

// The same for a whole `y`, where only one row counts
float noise_along(float x, float y) {
    float i = floor(x), f = fract(x);
    f = f * f * (3.0 - 2.0 * f);
    return mix(hash(vec2(i, y)), hash(vec2(i + 1.0, y)), f);
}

// Never more than this
const float HIGHEST = 0.94;

float ridges(float x, float seed) {
    float sum = 0.0, size = 0.5;
    for (int i = 0; i < 5; i++) {
        sum += size * (1.0 - abs(2.0 * noise_along(x, seed) - 1.0));
        x = x * 2.1 + 7.3;
        size *= 0.48;
    }
    return sum;
}

// One curtain: sharp at its lower edge, with rays that fade upwards
vec3 curtain(vec2 at, float t, float seed, float height) {
    float x = at.x + 0.10 * sin(at.y * 3.0 + t * 0.11 + seed);
    float fold = noise_along(x * 1.7 + t * 0.045, seed) + 0.45 * noise(vec2(x * 4.1 - t * 0.07, seed + 3.7));
    float above = at.y - (height + 0.26 * (fold - 0.7));
    // Nothing below the edge, and not everywhere is a curtain
    if (above <= -0.025) return vec3(0);
    float alive = smoothstep(0.15, 0.75, noise(vec2(x * 1.3 - t * 0.06, seed + 11.0 + t * 0.03)));
    if (alive <= 0.0) return vec3(0);
    float rays = 0.40 + 0.60 * noise(vec2(x * 26.0 + 5.0 * fold - t * 0.22, seed + t * 0.05));
    rays *= 0.75 + 0.25 * noise_along(x * 75.0 + 9.0 * fold + t * 0.3, seed);
    float light = smoothstep(-0.025, 0.02, above) * exp(-max(above, 0.0) * (6.5 + 4.0 * rays)) * rays;
    vec3 color = mix(vec3(0.08, 0.95, 0.52), vec3(0.42, 0.18, 0.85), smoothstep(0.0, 0.30, above));
    return color * light * alive;
}

vec3 sky(vec2 at, float t) {
    vec3 color = mix(vec3(0.007, 0.026, 0.050), vec3(0.002, 0.004, 0.016), smoothstep(0.25, 1.0, at.y));
    color += 0.80 * curtain(at, t, 1.0, 0.56);
    color += 0.55 * curtain(at * 1.15 + 0.4, t * 1.2, 5.0, 0.70);
    color += 0.35 * curtain(at * 0.80 - 0.9, t * 0.8, 9.0, 0.44);
    return color;
}

float stars(vec2 at, float t) {
    vec2 cell = floor(at * 70.0), in_cell = fract(at * 70.0) - 0.5;
    float which = hash(cell);
    if (which < 0.90) return 0.0;
    vec2 middle = 0.35 * (vec2(hash(cell + 3.1), hash(cell + 7.7)) * 2.0 - 1.0);
    float size = 0.05 + 0.07 * hash(cell + 1.3);
    float twinkle = 0.65 + 0.35 * sin(t * (0.6 + 1.8 * which * 9.0) + which * 90.0);
    return smoothstep(size, 0.0, length(in_cell - middle)) * twinkle;
}

void mainImage(out vec4 color, in vec2 pixel) {
    float t = iTime + 40.0;
    // The same in the middle of a display of any shape
    vec2 at = (pixel - vec2(0.5 * iResolution.x, 0.0)) / iResolution.y + vec2(0.8889, 0.0);
    const float shore = 0.20;

    // The lake is the sky upside down, moved by small waves
    bool lake = at.y < shore;
    vec2 seen = at;
    if (lake) {
        float depth = shore - at.y;
        seen.y = shore + depth * 1.5;
        seen.x += (noise(vec2(at.x * 9.0, at.y * 130.0 - t * 0.7)) - 0.5) * 0.10 * (0.15 + depth * 3.0);
    }

    // The mountains, only where they can be, and the sky only where they aren't
    float edge = 1.5 / iResolution.y;
    float far = shore + 0.05 - 0.06, near = shore - 0.01 - 0.05;
    bool mountains = seen.y < far + 0.20 * HIGHEST + edge;
    if (mountains) {
        far += 0.20 * ridges(seen.x * 1.3, 2.0);
        near += 0.16 * ridges(seen.x * 1.9 + 4.0, 6.0);
    }
    vec3 c = vec3(0);
    if (!mountains || seen.y > far - edge) {
        c = sky(seen, t);
        if (!lake && at.y > 0.3) {
            c += vec3(0.75, 0.85, 1.0) * stars(at, t) * smoothstep(0.3, 0.7, at.y) * 0.8;
        }
    }
    if (mountains) {
        vec3 mist = vec3(0.005, 0.030, 0.040);
        c = mix(c, mix(mist, vec3(0.003, 0.009, 0.018), smoothstep(shore, far, seen.y)), smoothstep(edge, -edge, seen.y - far));
        c = mix(c, mix(vec3(0.003, 0.016, 0.022), vec3(0.0005, 0.002, 0.005), smoothstep(shore, near, seen.y)), smoothstep(edge, -edge, seen.y - near));
    }
    if (lake) {
        c = c * 0.55 * smoothstep(-0.02, 0.17, at.y) + vec3(0.001, 0.004, 0.008);
    }

    c = 1.0 - exp(-c * 1.7);
    c = pow(c, vec3(1.0 / 2.2));
    color = vec4(c + (hash(pixel) - 0.5) / 255.0, 1.0);
}
