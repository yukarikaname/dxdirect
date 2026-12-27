/* dxdirect frontend shim — stand-in for winapifamily.h: every partition is
 * "present" on native hosts. */
#pragma once
#define WINAPI_FAMILY_APP 0x00000002
#define WINAPI_FAMILY_GAMES 0x00000004
#define WINAPI_FAMILY_PARTITION(x) 1
