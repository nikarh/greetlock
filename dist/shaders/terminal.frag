// The background of the theme "terminal": A phosphor screen. Columns of signs run down its right side.

float hash(vec2 p) {
    p = fract(p * vec2(123.34, 456.21));
    p += dot(p, p + 45.32);
    return fract(p.x * p.y);
}

float sign_at(vec2 cell, vec2 inside) {
    vec2 dot_ = floor(inside * vec2(5.0, 7.0));
    if (dot_.x > 3.0 || dot_.y > 5.0) return 0.0;
    return step(0.52, hash(cell * 1.37 + dot_ * 7.7));
}
void mainImage(out vec4 color, in vec2 pixel) {
    vec2 at = pixel / iResolution.xy;
    // A line of the theme's text, on a display with 27 inches
    float unit = iResolution.y / 67.2;
    vec2 p = vec2(pixel.x / (unit * 0.48), (iResolution.y - pixel.y) / unit);
    vec2 cell = floor(p);
    float speed = 2.0 + 5.0 * hash(vec2(cell.x, 3.0));
    float head = mod(iTime * speed + 90.0 * hash(vec2(cell.x, 9.0)), 74.0);
    float behind = head - cell.y;
    float trail = behind < 0.0 ? 0.0 : exp(-behind * 0.13);
    float changes = floor(iTime * (0.4 + hash(cell)) + 10.0 * hash(cell + 4.0));
    // The same signs again after a while: the hash of a number that only grows is 0 within an hour or two
    changes = mod(changes, 32.0);
    float lit = sign_at(cell + changes * 13.0, fract(p)) * trail * smoothstep(0.42, 1.0, at.x);
    vec3 c = vec3(0.012, 0.040, 0.026) + vec3(0.10, 0.62, 0.32) * lit * 0.75;
    c += vec3(0.5, 0.9, 0.65) * lit * step(behind, 1.0) * 0.5;
    c += vec3(0.0, 0.05, 0.025) * smoothstep(0.9, 0.0, distance(at, vec2(0.3, 0.6)));
    color = vec4(c, 1.0);
}
