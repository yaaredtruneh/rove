/* Open-addressing hash table with linear probing, written to revisit my senior thesis. */
#include <stdlib.h>
#include "hashtable.h"

static size_t probe(const table *t, uint64_t key) {
    size_t i = key & (t->cap - 1);
    while (t->keys[i] && t->keys[i] != key) i = (i + 1) & (t->cap - 1);
    return i;
}
