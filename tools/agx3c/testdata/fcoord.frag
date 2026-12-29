#version 450
layout(location = 0) out vec4 fragcolor;
void main() {
   fragcolor = vec4(gl_FragCoord.x, gl_FragCoord.y,
                    gl_FragCoord.x, gl_FragCoord.y);
}
