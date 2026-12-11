/* Headers that bindgen reads to generate the dibdrv types the DIB primitives use. */
#include "config.h"
#include <stdarg.h>
#include <stdlib.h>
#include "ntstatus.h"
#define WIN32_NO_STATUS
#include "windef.h"
#include "winbase.h"
#include "winternl.h"
#include "wingdi.h"
#include "ntgdi_private.h"
#include "dibdrv/dibdrv.h"
