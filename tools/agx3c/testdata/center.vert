#version 450
layout(location = 0) out vec4 vcolor;
void main() {
   int i = gl_VertexIndex;
   float x = (i == 1) ? 0.5 : ((i == 0) ? -0.5 : 0.0);
   float y = (i == 2) ? 0.5 : -0.5;
   gl_Position = vec4(x, y, 0.0, 1.0);
   vcolor = vec4(1.0, 0.0, 0.0, 1.0);
}
