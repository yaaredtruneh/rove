#include <stdint.h>
#include <stddef.h>

typedef struct { uint64_t *keys; void **vals; size_t cap; } table;
