/*
 * Glue between win32u and the vermouth-font Rust backend
 *
 * The backend lives in libs/vermouth-font. Wine's debug macros and the
 * WINAPI Nt* calls are C, so the Rust code reaches them through here.
 *
 * This library is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 */

#if 0
#pragma makedep unix
#endif

#include "config.h"

#include "ntstatus.h"
#define WIN32_NO_STATUS
#include "windef.h"
#include "winbase.h"
#include "winternl.h"
#include "ntgdi_private.h"
#include "wine/debug.h"

WINE_DEFAULT_DEBUG_CHANNEL(font);

int vermouth_font_debug_on( int level )
{
    switch (level)
    {
    case 0: return FIXME_ON(font);
    case 1: return ERR_ON(font);
    case 2: return WARN_ON(font);
    default: return TRACE_ON(font);
    }
}

void vermouth_font_debug( int level, const char *msg )
{
    switch (level)
    {
    case 0: FIXME( "%s\n", msg ); break;
    case 1: ERR( "%s\n", msg ); break;
    case 2: WARN( "%s\n", msg ); break;
    default: TRACE( "%s\n", msg ); break;
    }
}

UINT vermouth_font_system_lcid(void)
{
    LCID lcid = MAKELCID( MAKELANGID( LANG_ENGLISH, SUBLANG_DEFAULT ), SORT_DEFAULT );
    NtQueryDefaultLocale( FALSE, &lcid );
    return lcid;
}
