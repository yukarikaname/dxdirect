/* dxdirect frontend — minimal non-Windows shim for the vendored Microsoft
 * DirectX headers (third_party/directx-headers, MIT).
 *
 * Provides exactly what d3d12.h (+ d3dcommon.h / dxgiformat.h / dxgicommon.h)
 * needs to compile on native macOS/Linux toolchains: base integer types at
 * Windows widths, HRESULT, GUID/IID plumbing, IUnknown, the MIDL interface
 * declaration macros, and empty SAL-annotation stubs. d3d12.h is included
 * with COM_NO_WINDOWS_H so this header is pulled in through the shim's
 * rpc.h/rpcndr.h/oaidl.h/ocidl.h (see sibling files).
 *
 * Provenance: hand-written for dxdirect; type widths follow the Windows SDK
 * (ULONG/DWORD/UINT are 32-bit even on LP64 hosts). PE builds use the mingw
 * toolchain's own windows.h instead and never see this file. */
#pragma once

#ifndef DXD_FE_WINSHIM_H
#define DXD_FE_WINSHIM_H

#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
#include <type_traits>
#endif

/* ---- base types (Windows widths) ---- */
typedef unsigned char BYTE;
typedef unsigned short USHORT;
typedef short SHORT;
typedef unsigned int UINT;
typedef int INT;
typedef unsigned int ULONG;
typedef int LONG;
typedef unsigned int DWORD;
typedef int BOOL;
typedef unsigned char BOOLEAN;
typedef float FLOAT;
typedef double DOUBLE;
typedef char CHAR;
typedef void VOID;
typedef void *LPVOID;
typedef const void *LPCVOID;
typedef void *HANDLE;
typedef unsigned long long UINT64;
typedef long long INT64;
typedef unsigned int UINT32;
typedef int INT32;
typedef unsigned short UINT16;
typedef short INT16;
typedef unsigned char UINT8;
typedef signed char INT8;
typedef uintptr_t ULONG_PTR;
typedef intptr_t LONG_PTR;
typedef uintptr_t SIZE_T;
typedef struct _SECURITY_ATTRIBUTES {
    DWORD nLength;
    LPVOID lpSecurityDescriptor;
    BOOL bInheritHandle;
} SECURITY_ATTRIBUTES;
typedef SECURITY_ATTRIBUTES *LPSECURITY_ATTRIBUTES;
typedef void *HWND;
typedef struct _LUID {
    DWORD LowPart;
    LONG HighPart;
} LUID;
typedef LUID *PLUID;
typedef struct tagRECT {
    LONG left;
    LONG top;
    LONG right;
    LONG bottom;
} RECT;
typedef RECT *LPRECT;
typedef const RECT *LPCRECT;
#ifndef __stdcall
#define __stdcall
#endif
#ifndef WINAPI
#define WINAPI
#endif
#ifndef APIENTRY
#define APIENTRY
#endif
#ifndef __cdecl
#define __cdecl
#endif
#ifndef LPCSTR
typedef const char *LPCSTR;
typedef uint16_t WCHAR;   /* Windows WCHAR is a 16-bit UTF-16 code unit */
typedef WCHAR *LPWSTR;
typedef const WCHAR *LPCWSTR;
#endif
#ifndef LPSTR
typedef char *LPSTR;
#endif

/* ---- HRESULT ---- */
typedef int HRESULT;
#ifndef S_OK
#define S_OK ((HRESULT)0x00000000)
#define S_FALSE ((HRESULT)0x00000001)
#define E_FAIL ((HRESULT)0x80004005)
#define E_INVALIDARG ((HRESULT)0x80070057)
#define E_OUTOFMEMORY ((HRESULT)0x8007000E)
#define E_NOTIMPL ((HRESULT)0x80004001)
#define E_UNEXPECTED ((HRESULT)0x8000FFFF)
#define E_HANDLE ((HRESULT)0x80070006)
#define E_NOINTERFACE ((HRESULT)0x80004002)
#define E_POINTER ((HRESULT)0x80004003)
#endif
#ifndef SUCCEEDED
#define SUCCEEDED(hr) (((HRESULT)(hr)) >= 0)
#define FAILED(hr) (((HRESULT)(hr)) < 0)
#endif

/* ---- GUID / IID ---- */
typedef struct _GUID {
    uint32_t Data1;
    uint16_t Data2;
    uint16_t Data3;
    uint8_t Data4[8];
} GUID;
typedef GUID IID;
typedef GUID UUID;
typedef GUID CLSID;
typedef CLSID *LPCLSID;
typedef const CLSID *REFCLSID;
typedef const GUID *REFGUID;
typedef const IID *REFIID;
typedef const UUID *LPGUID;

#ifndef EXTERN_C
#ifdef __cplusplus
#define EXTERN_C extern "C"
#else
#define EXTERN_C extern
#endif
#endif

/* Windows guiddef.h semantics: DEFINE_GUID is a definition only in the one
 * translation unit that defines INITGUID before including the headers (the
 * frontend's d3d12_com_iids.cpp); everywhere else it is an extern
 * declaration. The vendored headers call DEFINE_GUID for every IID/CLSID, so
 * exactly one TU must opt in or nothing links. */
#ifdef INITGUID
#ifndef DEFINE_GUID
#define DEFINE_GUID(name, l, w1, w2, b1, b2, b3, b4, b5, b6, b7, b8) \
    EXTERN_C const GUID name = {                                     \
        (l), (w1), (w2), { (b1), (b2), (b3), (b4), (b5), (b6), (b7), (b8) } }
#endif
#else
#ifndef DEFINE_GUID
#define DEFINE_GUID(name, l, w1, w2, b1, b2, b3, b4, b5, b6, b7, b8) \
    EXTERN_C const GUID name;
#endif
#endif

/* ---- interface declaration plumbing (MIDL) ---- */
/* MSVC knows `interface` as a keyword; MIDL_INTERFACE(x) expands to
 * `struct __declspec(uuid(x))` on Windows — on native toolchains the
 * declspec is unavailable, so both collapse to plain `struct` (identical
 * vtable layout; UUIDs are carried by our own IID definitions). */
#ifndef interface
#define interface struct
#endif
#ifndef MIDL_INTERFACE
#define MIDL_INTERFACE(x) struct
#endif
#ifndef BEGIN_INTERFACE
#define BEGIN_INTERFACE
#define END_INTERFACE
#endif
#ifndef DECLSPEC_XFGVIRT
#define DECLSPEC_XFGVIRT(a, b)
#endif
#ifndef DECLSPEC_NOVTABLE
#define DECLSPEC_NOVTABLE
#endif
#ifndef STDMETHODCALLTYPE
#define STDMETHODCALLTYPE
#endif
#ifndef STDMETHODIMP
#define STDMETHODIMP HRESULT STDMETHODCALLTYPE
#endif

/* Old-style MIDL macros (objbase.h pattern, as in Wine/ReactOS) for the
 * DECLARE_INTERFACE blocks d3dcommon.h uses; C++ and C modes differ. */
#ifdef __cplusplus
#define STDMETHOD(method) virtual HRESULT STDMETHODCALLTYPE method
#define STDMETHOD_(type, method) virtual type STDMETHODCALLTYPE method
#define PURE = 0
#define THIS_
#define THIS void
#else
#define STDMETHOD(method) HRESULT(STDMETHODCALLTYPE *method)
#define STDMETHOD_(type, method) type(STDMETHODCALLTYPE *method)
#define PURE
#define THIS_ INTERFACE *This,
#define THIS INTERFACE *This
#endif
#ifndef DECLARE_INTERFACE
#define DECLARE_INTERFACE(iface) interface DECLSPEC_NOVTABLE iface
#endif
#ifndef DECLARE_INTERFACE_
#define DECLARE_INTERFACE_(iface, ibase) interface DECLSPEC_NOVTABLE iface : public ibase
#endif

/* ---- SAL annotations: all empty ---- */
#define _In_
#define _In_opt_
#define _Out_
#define _Inout_
#define _In_z_
#define _Out_z_
#define _In_opt_z_
#define _Out_opt_z_
#define _Field_z_
#define _In_reads_(x)
#define _In_reads_opt_(x)
#define _In_reads_bytes_(x)
#define _In_reads_bytes_opt_(x)
#define _In_count_(x)
#define _In_opt_count_(x)
#define _In_range_(a, b)
#define _Inexpressible_(x)
#define _Inout_count_(x)
#define _Inout_updates_(x)
#define _Inout_updates_bytes_(x)
#define _Out_writes_(x)
#define _Out_writes_opt_(x)
#define _Out_writes_bytes_(x)
#define _Out_writes_bytes_opt_(x)
#define _Out_writes_to_(x, y)
#define _Outptr_(x)
#define _Outptr_opt_(x)
#define _Outptr_result_bytebuffer_(x)
#define _Outptr_opt_result_bytebuffer_(x)
#define _Outptr_opt_result_maybenull_
#define _Ret_maybenull_(x)
#define _Ret_notnull_
#define _Deref_out_
#define _Deref_out_opt_
#define _Success_(x)
#define _Return_type_(x)
#define _Always_(x)
#define _Field_size_(x)
#define _Field_size_opt_(x)
#define _Field_size_full_(x)
#define _Field_size_bytes_(x)
#define _Field_size_bytes_opt_(x)
#define _Field_size_bytes_full_(x)
#define _Field_size_bytes_full_opt_(x)
#define _COM_Outptr_
#define _COM_Outptr_opt_
#define _COM_Outptr_result_maybenull_
#define _Out_opt_
#define _Inout_opt_
#define _Use_decl_annotations_

/* ---- COM base ---- */
struct IUnknown {
    virtual HRESULT STDMETHODCALLTYPE QueryInterface(REFIID riid, void **ppvObject) = 0;
    virtual ULONG STDMETHODCALLTYPE AddRef() = 0;
    virtual ULONG STDMETHODCALLTYPE Release() = 0;
};

#ifndef IsEqualGUID
#define IsEqualGUID(a, b) (memcmp(&(a), &(b), sizeof(GUID)) == 0)
#endif

/* Windows SDK flag-enum operator set (C++ only). */
#ifdef __cplusplus
#define DEFINE_ENUM_FLAG_OPERATORS(ENUMTYPE)                                          \
    extern "C++" {                                                                    \
    inline constexpr ENUMTYPE operator|(ENUMTYPE a, ENUMTYPE b)                       \
    {                                                                                 \
        return static_cast<ENUMTYPE>(static_cast<std::underlying_type_t<ENUMTYPE>>(a) \
                                     | static_cast<std::underlying_type_t<ENUMTYPE>>(b)); \
    }                                                                                 \
    inline constexpr ENUMTYPE operator&(ENUMTYPE a, ENUMTYPE b)                       \
    {                                                                                 \
        return static_cast<ENUMTYPE>(static_cast<std::underlying_type_t<ENUMTYPE>>(a) \
                                     & static_cast<std::underlying_type_t<ENUMTYPE>>(b)); \
    }                                                                                 \
    inline constexpr ENUMTYPE operator^(ENUMTYPE a, ENUMTYPE b)                       \
    {                                                                                 \
        return static_cast<ENUMTYPE>(static_cast<std::underlying_type_t<ENUMTYPE>>(a) \
                                     ^ static_cast<std::underlying_type_t<ENUMTYPE>>(b)); \
    }                                                                                 \
    inline constexpr ENUMTYPE operator~(ENUMTYPE a)                                   \
    {                                                                                 \
        return static_cast<ENUMTYPE>(                                                 \
            ~static_cast<std::underlying_type_t<ENUMTYPE>>(a));                       \
    }                                                                                 \
    inline constexpr ENUMTYPE &operator|=(ENUMTYPE &a, ENUMTYPE b)                    \
    {                                                                                 \
        a = a | b;                                                                    \
        return a;                                                                     \
    }                                                                                 \
    inline constexpr ENUMTYPE &operator&=(ENUMTYPE &a, ENUMTYPE b)                    \
    {                                                                                 \
        a = a & b;                                                                    \
        return a;                                                                     \
    }                                                                                 \
    inline constexpr ENUMTYPE &operator^=(ENUMTYPE &a, ENUMTYPE b)                    \
    {                                                                                 \
        a = a ^ b;                                                                    \
        return a;                                                                     \
    }                                                                                 \
    }
#else
#define DEFINE_ENUM_FLAG_OPERATORS(ENUMTYPE)
#endif

#endif /* DXD_FE_WINSHIM_H */