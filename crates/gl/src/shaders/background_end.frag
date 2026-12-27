
void main() {
    vec4 color = vec4(0.0, 0.0, 0.0, 1.0);
    mainImage(color, vec2(place.x, 1.0 - place.y) * pixels);
    greetlock_result = vec4(clamp(color.rgb, 0.0, 1.0), 1.0);
}
