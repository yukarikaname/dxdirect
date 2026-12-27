/* Minimal C dumper: agx_create_device + the exact agx_bo_alloc path, with
 * the request/response bytes printed for byte-diffing against the Rust
 * buffer::alloc port. Build+run: sh tests/c_dumper.sh */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <IOKit/IOKitLib.h>
#include "agx/agx.h"

int main(void)
{
  Agx_Device device;
  if (!agx_create_device(&device))
  {
    fprintf(stderr, "device open failed\n");
    return 1;
  }
  fprintf(stderr, "device open OK\n");
  bool usc_ok = agx_usc_profile_init(device);
  fprintf(stderr, "usc_profile_init: %s\n", usc_ok ? "ok" : "FAILED");

  Agx_Bo_Desc desc;
  agx_bo_desc_init(&desc);
  agx_bo_desc_set_size(&desc, 4096);
  agx_bo_desc_set_cpu_visible(&desc, true);

  fprintf(stderr, "desc (%zu bytes):\n", sizeof(desc));
  const uint8_t* b = (const uint8_t*)&desc;
  for (size_t i = 0; i < sizeof(desc); i += 16)
  {
    fprintf(stderr, "  +%03zx:", i);
    for (size_t k = 0; k < 16 && i + k < sizeof(desc); ++k)
    {
      fprintf(stderr, " %02x", b[i + k]);
    }
    fprintf(stderr, "\n");
  }

  Agx_Create_Bo_Resp resp;
  memset(&resp, 0, sizeof(resp));
  size_t resp_size = sizeof(resp);
  kern_return_t ret =
      IOConnectCallMethod(device.agx, AGX_SELECTOR_ALLOCATE_MEM, NULL, 0, &desc, sizeof(desc),
                          NULL, 0, &resp, &resp_size);
  fprintf(stderr, "ALLOCATE_MEM rc=0x%x resp_size=%zu\n", (unsigned)ret, resp_size);
  if (ret == 0)
  {
    fprintf(stderr,
            "resp: gpu_va=%#llx cpu=%#llx index=%u guid=%#llx root_size=%#llx\n",
            (unsigned long long)resp.gpu_va, (unsigned long long)resp.cpu, resp.index,
            (unsigned long long)resp.guid, (unsigned long long)resp.root_size);
    Agx_Bo bo = agx_bo_alloc(device, &desc);
    fprintf(stderr, "agx_bo_alloc: index=%u gpu_va=%#llx cpu=%p\n", bo.index,
            (unsigned long long)bo.gpu_va, bo.cpu);
  }
  return ret == 0 ? 0 : 1;
}
