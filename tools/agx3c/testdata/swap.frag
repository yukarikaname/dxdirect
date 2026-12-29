#version 450
layout(location = 0) in vec4 vcolor;
layout(location = 0) out vec4 fragcolor;
void main() {
   fragcolor = vec4(vcolor.g, vcolor.r, vcolor.b, vcolor.a);
}
