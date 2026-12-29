// The background of the theme "poster": Three plain shapes that pass each other.

float disc(vec2 at, vec2 middle, float size) {
    float edge = 0.75 / iResolution.y;
    return smoothstep(size + edge, size - edge, distance(at, middle));
}
void mainImage(out vec4 color, in vec2 pixel) {
    vec2 at = pixel / iResolution.y;
    float wide = iResolution.x / iResolution.y, t = iTime * 0.10;
    vec3 red = vec3(0.898, 0.196, 0.137), cream = vec3(0.965, 0.933, 0.870), black = vec3(0.086, 0.078, 0.078);
    vec2 middle = vec2(wide - 0.50, 0.60);
    vec2 other = middle + 0.34 * vec2(cos(t + 0.9), sin(t + 0.9));
    float a = disc(at, middle, 0.33), b = disc(at, other, 0.21);
    vec3 c = mix(red, cream, a);
    c = mix(c, black, b);
    c = mix(c, red, a * b);
    float small = disc(at, middle + 0.42 * vec2(cos(-t * 1.7 + 3.4), sin(-t * 1.7 + 3.4)), 0.035);
    c = mix(c, cream, small * (1.0 - a));
    c = mix(c, black, small * a);
    color = vec4(c, 1.0);
}
