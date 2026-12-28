#!/usr/bin/env python3
"""Generate COM scaffolding for the dxdirect D3D12 frontend from the vendored
Microsoft DirectX headers (third_party/directx-headers/directx/d3d12.h).

Outputs frontend/generated/d3d12_com_gen.inc containing:
  1. IID definitions (UUIDs parsed from the MIDL_INTERFACE attributes),
     compiled into exactly one TU when DXD_DEFINE_D3D12_IIDS is defined.
  2. Per-interface stub macros DXD_STUBS_<NAME>: E_NOTIMPL/void/{} overrides
     for every method EXCEPT the IUnknown trio, the shared ID3D12Object/
     ID3D12DeviceChild methods, and a per-interface hand-implemented list.
     Parameter names are stripped; the compiler validates the signatures.

Usage: python3 tools/gen_d3d12_com.py
"""
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
HEADER = ROOT / "third_party/directx-headers/directx/d3d12.h"
OUT = ROOT / "frontend/generated/d3d12_com_gen.inc"

# Interfaces we generate stubs for, with the methods the frontend implements
# by hand (excluded from the stub macros). Only the IUnknown trio is excluded
# (the concrete classes provide it); the ID3D12Object/ID3D12DeviceChild
# surface becomes E_NOTIMPL stubs, which is fine for the mock spine.
TRIO = {"QueryInterface", "AddRef", "Release"}
INTERFACE_CONFIG = {
    "ID3D12Device": {
        "CreateCommandQueue", "CreateCommandAllocator", "CreateCommandList",
        "CreateComputePipelineState", "CreateGraphicsPipelineState",
        "CreateFence", "GetDeviceRemovedReason",
        "CreateCommittedResource", "CreatePlacedResource", "CreateReservedResource",
        "CreateDescriptorHeap", "GetDescriptorHandleIncrementSize",
        "CreateShaderResourceView", "CreateUnorderedAccessView",
        "CreateRenderTargetView", "CreateDepthStencilView",
        "CreateRootSignature",
    },
    "ID3D12CommandQueue": {"ExecuteCommandLists", "Signal", "Wait"},
    "ID3D12GraphicsCommandList": {
        "SetPipelineState", "Dispatch", "Close", "Reset",
        "CopyBufferRegion", "CopyTextureRegion", "CopyResource",
        "ResourceBarrier", "SetComputeRootDescriptorTable",
        "SetGraphicsRootSignature", "SetGraphicsRootDescriptorTable",
        "OMSetRenderTargets", "ClearRenderTargetView",
        "IASetVertexBuffers", "IASetIndexBuffer", "IASetPrimitiveTopology",
        "DrawInstanced", "DrawIndexedInstanced",
        "RSSetViewports", "RSSetScissorRects", "SetDescriptorHeaps",
    },
    "ID3D12CommandAllocator": {"Reset"},
    "ID3D12Fence": {"GetCompletedValue", "SetEventOnCompletion", "Signal", "SetValue"},
    "ID3D12PipelineState": set(),
    "ID3D12Resource": {"Map", "Unmap", "GetDesc", "GetGPUVirtualAddress"},
    "ID3D12DescriptorHeap": {
        "GetDesc", "GetCPUDescriptorHandleForHeapStart",
        "GetGPUDescriptorHandleForHeapStart",
    },
    "ID3D12RootSignature": set(),
}

SAL_RE = re.compile(r"_([A-Z][A-Za-z_0-9]*)\b\s*")
IFACE_RE = re.compile(
    r'MIDL_INTERFACE\("([0-9a-fA-F-]{36})"\)\s*\n\s*(\w+)\s*:\s*public\s+(\w+)\s*\{(.*?)\n\s*\};',
    re.DOTALL,
)
METHOD_RE = re.compile(
    r"virtual\s+(.*?)\s+STDMETHODCALLTYPE\s+(\w+)\s*\((.*?)\)\s*=\s*0\s*;",
    re.DOTALL,
)


SAL_TOKEN_RE = re.compile(r"_([A-Z][A-Za-z_0-9]*)_\b")


def strip_sal(text: str) -> str:
    """Remove SAL annotations, skipping balanced parentheses so annotations
    with nested calls (e.g. _In_reads_bytes_(N*sizeof(UINT))) vanish whole."""
    out, i = [], 0
    while i < len(text):
        m = SAL_TOKEN_RE.search(text, i)
        if not m:
            out.append(text[i:])
            break
        out.append(text[i:m.start()])
        j = m.end()
        while j < len(text) and text[j] in " \t":
            j += 1
        if j < len(text) and text[j] == "(":
            depth, j = 0, j
            while j < len(text):
                if text[j] == "(":
                    depth += 1
                elif text[j] == ")":
                    depth -= 1
                    if depth == 0:
                        j += 1
                        break
                j += 1
        out.append(" ")
        i = m.end() if text[m.end():m.end()+1] != "(" else j
        i = j
    return " ".join("".join(out).split())


def split_params(args: str):
    """Split a MIDL parameter list on top-level commas."""
    params, depth, cur = [], 0, ""
    for ch in args:
        if ch in "(<":
            depth += 1
        elif ch in ")>":
            depth -= 1
        if ch == "," and depth == 0:
            params.append(cur)
            cur = ""
        else:
            cur += ch
    if cur.strip():
        params.append(cur)
    return [strip_sal(p) for p in params]


def type_of(param: str) -> str:
    """Strip the trailing parameter name, keeping the type (stub signatures
    are name-free so -Wunused-parameter never fires)."""
    p = " ".join(param.split())
    if p in ("void", ""):
        return "void"
    # Unnamed array parameter: "const FLOAT ColorRGBA[4]" -> "const FLOAT[4]".
    m = re.match(r"^(.*?)([A-Za-z_]\w*)\s*(\[\s*\d*\s*\])$", p)
    if m:
        return m.group(1).strip() + m.group(3).replace(" ", "")
    # Pointer/scalar: drop the trailing identifier.
    m = re.match(r"^(.*[\s*])([A-Za-z_]\w*)$", p)
    if m:
        return m.group(1).strip()
    return p


def stub_return(ret: str) -> str:
    r = ret.strip()
    if r == "HRESULT":
        return "return E_NOTIMPL;"
    if r in ("void", "VOID"):
        return ""
    return "return {};"


def uuid_to_init(uuid: str) -> str:
    parts = uuid.split("-")
    d1 = int(parts[0], 16)
    d2 = int(parts[1], 16)
    d3 = int(parts[2], 16)
    b = [int(x, 16) for x in "".join(parts[3:])]
    return (
        f"0x{d1:08x}, 0x{d2:04x}, 0x{d3:04x}, {{ "
        + ", ".join(f"0x{x:02x}" for x in b)
        + " }"
    )


def chain(name: str, interfaces: dict):
    """The interface plus all ancestors, most-derived first."""
    out, cur, seen = [], name, set()
    while cur and cur not in seen and cur in interfaces:
        seen.add(cur)
        out.append(cur)
        cur = interfaces[cur]["base"]
        if cur == "IUnknown":
            break
    return out


def chain_methods(name: str, interfaces: dict):
    """Union of methods across the chain; a name defined by a more derived
    interface wins (C++ override semantics)."""
    merged: dict = {}
    for iface in chain(name, interfaces):  # most-derived first
        for ret, mname, params in interfaces[iface]["methods"]:
            if mname not in merged:
                merged[mname] = (ret, mname, params)
    return list(merged.values())


def keep_nonwindows_branch(text: str) -> str:
    """The headers wrap out-parameter methods in
    `#if defined(_MSC_VER) || !defined(_WIN32) ... #else <pointer+RetVal
    form> #endif`. On non-Windows targets the first branch is always active,
    so drop the `#else` branches (matching one nesting level)."""
    out, mode = [], "normal"  # mode: normal | keep | drop
    for line in text.splitlines():
        stripped = line.strip()
        if mode == "normal":
            if stripped == "#if defined(_MSC_VER) || !defined(_WIN32)":
                mode, depth = "keep", 1
                out.append(line)
                continue
            out.append(line)
        elif mode == "keep":
            if stripped.startswith("#if"):
                depth += 1
            elif stripped.startswith("#elif") or stripped == "#else":
                if depth == 1 and stripped == "#else":
                    mode = "drop"
                    continue
            elif stripped.startswith("#endif"):
                depth -= 1
                if depth == 0:
                    mode = "normal"
            out.append(line)
        else:  # drop
            if stripped.startswith("#if"):
                depth += 1
            elif stripped.startswith("#endif"):
                depth -= 1
                if depth == 0:
                    mode = "normal"
            # line discarded
    return "\n".join(out)


def main() -> int:
    text = keep_nonwindows_branch(HEADER.read_text(errors="replace"))
    interfaces = {}
    for m in IFACE_RE.finditer(text):
        uuid, name, base, body = m.groups()
        methods = []
        for mm in METHOD_RE.finditer(body):
            ret, mname, args = mm.groups()
            params = [type_of(a) for a in split_params(args)]
            methods.append((ret.strip(), mname, params))
        interfaces[name] = {"uuid": uuid, "base": base, "methods": methods}
    if not interfaces:
        print("no interfaces parsed", file=sys.stderr)
        return 1

    # No IID definitions are emitted: the vendored headers define every IID
    # through the shim's DEFINE_GUID (per-TU internal linkage), so the
    # frontend references IID_ID3D12Device &c. straight from d3d12.h.

    out = [
        "/* Generated by tools/gen_d3d12_com.py from the vendored Microsoft",
        " * DirectX-Headers (MIT). Do not edit by hand.",
        " */",
        "#pragma once",
        "",
    ]

    for name, cfg in INTERFACE_CONFIG.items():
        stubs = [f"#define DXD_STUBS_{name} \\"]
        lines = []
        for ret, mname, params in chain_methods(name, interfaces):
            if mname in TRIO or mname in cfg:
                continue
            sig_params = ", ".join(params)
            body = stub_return(ret)
            lines.append(
                f"    {ret} STDMETHODCALLTYPE {mname}({sig_params}) override {{ {body} }}"
            )
        stubs.append(" \\\n".join(lines))
        out.append("\n".join(stubs))
        out.append("")

    OUT.parent.mkdir(parents=True, exist_ok=True)
    OUT.write_text("\n".join(out))
    n_methods = sum(len(v["methods"]) for v in interfaces.values())
    print(
        f"parsed {len(interfaces)} interfaces ({n_methods} methods); "
        f"wrote {OUT.relative_to(ROOT)} ({OUT.stat().st_size} bytes)"
    )
    for name in INTERFACE_CONFIG:
        allm = chain_methods(name, interfaces)
        stub_count = len([m for m in allm if m[1] not in TRIO | INTERFACE_CONFIG[name]])
        print(f"  {name}: chain {len(allm)} methods, {stub_count} stubbed, "
              f"{len([m for m in allm if m[1] in INTERFACE_CONFIG[name]])} hand-implemented")
    return 0


if __name__ == "__main__":
    sys.exit(main())