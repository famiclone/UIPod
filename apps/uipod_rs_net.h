/***************************************************************************
 * UIPod: Transitional C ABI header for pure-Rust HTTP/HTTPS (`uipod-net`).
 *
 * Used by `apps/main.c` (to register Rockbox's cooperative `yield` callback)
 * and direct C HTTP callers (`apps/uipod_autoeq.c`).
 ****************************************************************************/
#ifndef UIPOD_RS_NET_H
#define UIPOD_RS_NET_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

void uipod_rs_net_register_coroutine_yield(void (*yield_fn)(void));

int32_t uipod_rs_http_get_text(
    const char *url_utf8,
    const char *accept_utf8,
    char *out_buf,
    size_t out_cap,
    size_t *out_len,
    char *err_buf,
    size_t err_cap
);

int32_t uipod_rs_http_download_file(
    const char *url_utf8,
    const char *accept_utf8,
    const char *dest_path_utf8,
    size_t max_bytes,
    char *err_buf,
    size_t err_cap
);

#ifdef __cplusplus
}
#endif

#endif /* UIPOD_RS_NET_H */
