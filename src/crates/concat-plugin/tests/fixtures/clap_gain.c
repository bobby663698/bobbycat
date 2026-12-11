/* SPDX-License-Identifier: AGPL-3.0-or-later */
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#if defined(_WIN32)
#define API_EXPORT __declspec(dllexport)
#else
#define API_EXPORT __attribute__((visibility("default")))
#endif

typedef struct { uint32_t major, minor, revision; } Version;
typedef struct { Version version; const char *id, *name; } Descriptor;
typedef struct Header { uint32_t size, time; uint16_t space, type; uint32_t flags; } Header;
typedef struct {
    Header header;
    uint32_t id;
    void *cookie;
    int32_t note;
    int16_t port, channel, key;
    double value;
} ParamEvent;

typedef struct Events Events;
struct Events {
    const void *context;
    uint32_t (*size)(const Events *);
    const Header *(*get)(const Events *, uint32_t);
};
typedef struct {
    float **data32;
    double **data64;
    uint32_t channels, latency;
    uint64_t constant_mask;
} Buffer;
typedef struct {
    int64_t steady_time;
    uint32_t frames;
    const void *transport;
    const Buffer *inputs;
    Buffer *outputs;
    uint32_t input_count, output_count;
    const Events *events;
    const void *output_events;
} Process;

typedef struct Plugin Plugin;
struct Plugin {
    const Descriptor *descriptor;
    void *data;
    bool (*init)(const Plugin *);
    void (*destroy)(const Plugin *);
    bool (*activate)(const Plugin *, double, uint32_t, uint32_t);
    void (*deactivate)(const Plugin *);
    bool (*start)(const Plugin *);
    void (*stop)(const Plugin *);
    void (*reset)(const Plugin *);
    int32_t (*process)(const Plugin *, const Process *);
    const void *(*extension)(const Plugin *, const char *);
    void (*on_main_thread)(const Plugin *);
};

typedef struct {
    uint32_t id;
    char name[256];
    uint32_t flags, channels;
    const char *type;
    uint32_t pair;
} Port;

typedef struct {
    uint32_t id, flags;
    void *cookie;
    char name[256], module[1024];
    double minimum, maximum, default_value;
} Param;

static const Descriptor descriptor = {{1, 2, 0}, "org.bobbycat.fixture.gain", "Fixture gain"};
typedef struct { Plugin api; double gain; } Gain;

static bool yes(const Plugin *plugin) { return plugin != NULL; }
static void noop(const Plugin *plugin) { (void)plugin; }
static void destroy(const Plugin *plugin) { free(plugin->data); }
static bool activate(const Plugin *plugin, double rate, uint32_t min, uint32_t max) {
    return plugin != NULL && rate == 48000.0 && min == 1 && max == 1024;
}
static int32_t process(const Plugin *plugin, const Process *block) {
    if (block->input_count != 1 || block->output_count != 1 ||
        block->inputs->channels != 2 || block->outputs->channels != 2 ||
        !block->inputs->data32 || !block->outputs->data32) {
        return 0;
    }
    Gain *state = plugin->data;
    for (uint32_t i = 0; i < block->events->size(block->events); ++i) {
        const Header *header = block->events->get(block->events, i);
        if (header && header->type == 5 && header->space == 0 && header->size == sizeof(ParamEvent)) {
            const ParamEvent *change = (const ParamEvent *)header;
            if (change->id == 29 && change->note == -1 && change->key == -1) {
                state->gain = change->value;
            }
        }
    }
    for (uint32_t channel = 0; channel < 2; ++channel) {
        for (uint32_t frame = 0; frame < block->frames; ++frame) {
            block->outputs->data32[channel][frame] =
                block->inputs->data32[channel][frame] * (float)state->gain;
        }
    }
    return 1;
}

static uint32_t ports_count(const Plugin *plugin, bool input) { (void)input; return plugin != NULL; }
static bool port(const Plugin *plugin, uint32_t index, bool input, Port *port) {
    if (!plugin || index != 0) { return false; }
    *port = (Port){.id = 0, .flags = 1, .channels = 2, .type = "stereo", .pair = 0};
    strcpy(port->name, input ? "Input" : "Output");
    return true;
}
static const struct {
    uint32_t (*count)(const Plugin *, bool);
    bool (*get)(const Plugin *, uint32_t, bool, Port *);
} ports = {ports_count, port};

static uint32_t params_count(const Plugin *plugin) { return plugin != NULL; }
static bool parameter(const Plugin *plugin, uint32_t index, Param *param) {
    if (!plugin || index != 0) { return false; }
    *param = (Param){.id = 29, .minimum = 0.0, .maximum = 2.0, .default_value = 1.0};
    strcpy(param->name, "Gain");
    return true;
}
static const struct {
    uint32_t (*count)(const Plugin *);
    bool (*get)(const Plugin *, uint32_t, Param *);
} params = {params_count, parameter};

static const void *extension(const Plugin *plugin, const char *id) {
    if (!plugin) { return NULL; }
    if (strcmp(id, "clap.audio-ports") == 0) { return &ports; }
    if (strcmp(id, "clap.params") == 0) { return &params; }
    return NULL;
}

typedef struct Factory Factory;
struct Factory {
    uint32_t (*count)(const Factory *);
    const Descriptor *(*describe)(const Factory *, uint32_t);
    const Plugin *(*create)(const Factory *, const void *, const char *);
};
static uint32_t factory_count(const Factory *factory) { return factory != NULL; }
static const Descriptor *describe(const Factory *factory, uint32_t index) {
    return factory && index == 0 ? &descriptor : NULL;
}
static const Plugin *create(const Factory *factory, const void *host, const char *id) {
    if (!factory || !host || strcmp(id, descriptor.id) != 0) { return NULL; }
    Gain *effect = calloc(1, sizeof(*effect));
    if (!effect) { return NULL; }
    effect->gain = 1.0;
    effect->api = (Plugin){
        &descriptor, effect, yes, destroy, activate, noop, yes, noop, noop, process, extension, noop,
    };
    return &effect->api;
}
static const Factory factory = {factory_count, describe, create};

static bool init(const char *path) { return path != NULL && *path != 0; }
static void deinit(void) {}
static const void *get_factory(const char *id) {
    return strcmp(id, "clap.plugin-factory") == 0 ? &factory : NULL;
}
API_EXPORT const struct {
    Version version;
    bool (*init)(const char *);
    void (*deinit)(void);
    const void *(*factory)(const char *);
} clap_entry = {{1, 2, 0}, init, deinit, get_factory};
