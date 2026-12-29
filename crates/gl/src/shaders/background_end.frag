
void main() {
    vec4 color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(color, aside + vec2(place.x, 1.0 - place.y) * window);
    float alpha = OVERLAY ? clamp(color.a, 0.0, 1.0) : 1.0;
    greetlock_result = vec4(clamp(color.rgb, 0.0, 1.0) * alpha, alpha);
}
