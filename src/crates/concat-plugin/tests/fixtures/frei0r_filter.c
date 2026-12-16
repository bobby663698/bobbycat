// SPDX-License-Identifier: AGPL-3.0-or-later
#include <stdint.h>
#include <stdlib.h>

struct info {
    const char *name, *author;
    int kind, color, abi, major, minor, count;
    const char *explanation;
};
struct param_info {
    const char *name;
    int kind;
    const char *explanation;
};
struct filter {
    unsigned width, height;
    double amount;
};

int f0r_init(void) { return 1; }
void f0r_deinit(void) {}
void f0r_get_plugin_info(struct info *out) {
    *out = (struct info){NAME, "BobbyCat", KIND, COLOR, 1, 1, 0, 1, ""};
}
void f0r_get_param_info(struct param_info *out, int index) {
    *out = (struct param_info){"Amount", 1, ""};
}
void *f0r_construct(unsigned width, unsigned height) {
    if (width % 8 || height % 8) return NULL;
    struct filter *filter = malloc(sizeof(*filter));
    if (filter) *filter = (struct filter){width, height, 0.5};
    return filter;
}
void f0r_destruct(void *instance) { free(instance); }
void f0r_get_param_value(void *instance, double *value, int index) {
    *value = ((struct filter *)instance)->amount;
}
void f0r_set_param_value(void *instance, double *value, int index) {
    ((struct filter *)instance)->amount = *value;
}
void f0r_update(void *instance, double time, const uint32_t *in, uint32_t *out) {
    const struct filter *filter = instance;
    if ((uintptr_t)in % 16 || (uintptr_t)out % 16) return;
    const uint8_t *src = (const uint8_t *)in;
    uint8_t *dst = (uint8_t *)out;
    for (unsigned i = 0; i < filter->width * filter->height * 4; i += 4) {
        for (unsigned c = 0; c < 4; ++c) dst[i + c] = src[i + c];
        dst[i + (COLOR == 0 ? 2 : 0)] = filter->amount * 200;
    }
}
