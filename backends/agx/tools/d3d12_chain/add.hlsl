// The D3D12 counterpart of add_comp/add1 — same shape as the vk bench
// kernel: o[i] = a[i] + b[i] over 64-thread dispatches.
RWBuffer<float> A : register(u0);
RWBuffer<float> B : register(u1);
RWBuffer<float> O : register(u2);

[numthreads(64, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    O[tid.x] = A[tid.x] + B[tid.x];
}