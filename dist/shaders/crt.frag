// The glass of an old screen, for on top of everything (overlay = true): lines, and darker towards the edges.

void mainImage(out vec4 color, in vec2 pixel) {
    vec2 at = pixel / iResolution.xy, v = at * (1.0 - at);
    float light = 0.90 + 0.10 * sin(pixel.y * 6.2831853 / 3.0);
    light *= clamp(pow(v.x * v.y * 18.0, 0.08), 0.0, 1.0);
    color = vec4(0.0, 0.0, 0.0, 1.0 - light);
}
