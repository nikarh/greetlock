// A rectangle, grown on all sides for soft edges

uniform vec2 surface;
uniform vec4 rect;
uniform float grow;
uniform float up;

// From the center of the rectangle, in pixels
out vec2 from_center;
// 0 to 1 over the rectangle
out vec2 place;

void main() {
    vec2 corner = vec2(float(gl_VertexID & 1), float(gl_VertexID >> 1));
    vec2 pixel = rect.xy - grow + corner * (rect.zw + 2.0 * grow);
    from_center = pixel - rect.xy - rect.zw * 0.5;
    place = (pixel - rect.xy) / rect.zw;
    vec2 position = pixel / surface * 2.0 - 1.0;
    gl_Position = vec4(position.x, -position.y * up, 0.0, 1.0);
}
