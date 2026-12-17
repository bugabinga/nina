// Request feedback on Nina's own Wayland connection, including Mesa WSI commits.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <stdlib.h>
#include <stdatomic.h>
#include <string.h>
#include <wayland-client.h>
#include "presentation.h"

static struct wp_presentation *presentation;
static struct wl_event_queue *queue;
static struct wl_display *display;

static void global(void *data, struct wl_registry *registry, uint32_t name, const char *interface,
                   uint32_t version)
{
    if (!strcmp(interface, "wp_presentation"))
        presentation = wl_registry_bind(registry, name, &wp_presentation_interface, 1);
}

static void removed(void *data, struct wl_registry *registry, uint32_t name) {}
static const struct wl_registry_listener registry_listener = {global, removed};

static void initialize(struct wl_display *connection)
{
    display = connection;
    queue = wl_display_create_queue(display);
    struct wl_display *wrapper = wl_proxy_create_wrapper(display);
    if (!wrapper || !queue)
        _Exit(1);
    wl_proxy_set_queue((struct wl_proxy *)wrapper, queue);
    struct wl_registry *registry = wl_display_get_registry(wrapper);
    wl_proxy_wrapper_destroy(wrapper);
    if (!registry || wl_registry_add_listener(registry, &registry_listener, NULL) ||
        wl_display_roundtrip_queue(display, queue) < 0 || !presentation)
        _Exit(1);
    wl_registry_destroy(registry);
}

// The Weston protocol logger observes the events when sent, not when dispatched.
static void sync_output(void *data, struct wp_presentation_feedback *f, struct wl_output *o) {}
static void discarded(void *data, struct wp_presentation_feedback *f)
{
    wp_presentation_feedback_destroy(f);
}
static void presented(void *data, struct wp_presentation_feedback *f, uint32_t hi, uint32_t lo,
                      uint32_t ns, uint32_t refresh, uint32_t seq_hi, uint32_t seq_lo,
                      uint32_t flags)
{
    wp_presentation_feedback_destroy(f);
}
static const struct wp_presentation_feedback_listener listener = {sync_output, presented,
                                                                  discarded};

struct wl_proxy *wl_proxy_marshal_array_flags(struct wl_proxy *proxy, uint32_t opcode,
                                              const struct wl_interface *interface,
                                              uint32_t version, uint32_t flags,
                                              union wl_argument *args)
{
    static _Thread_local typeof(&wl_proxy_marshal_array_flags) send;
    if (!send && !(send = dlsym(RTLD_NEXT, "wl_proxy_marshal_array_flags")))
        _Exit(1);
    if (opcode == WL_SURFACE_COMMIT && !strcmp(wl_proxy_get_class(proxy), "wl_surface")) {
        // Two concurrent committers could interleave feedback requests.
        static atomic_flag committing = ATOMIC_FLAG_INIT;
        if (atomic_flag_test_and_set(&committing))
            _Exit(1);
        struct wl_display *connection = wl_proxy_get_display(proxy);
        if (!display)
            initialize(connection);
        if (connection != display || wl_display_dispatch_queue_pending(display, queue) < 0)
            _Exit(1);
        struct wp_presentation_feedback *f =
            wp_presentation_feedback(presentation, (struct wl_surface *)proxy);
        if (!f || wp_presentation_feedback_add_listener(f, &listener, NULL))
            _Exit(1);
        struct wl_proxy *result = send(proxy, opcode, interface, version, flags, args);
        atomic_flag_clear(&committing);
        return result;
    }
    return send(proxy, opcode, interface, version, flags, args);
}
