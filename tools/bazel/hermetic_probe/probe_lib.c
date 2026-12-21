#include "probe_lib.h"

#include <stdint.h>
#include <string.h>

int probe_value(void) {
    const char *token = "hermetic";
    uint32_t length = (uint32_t)strlen(token);
    return (int)(length * 6u);
}
