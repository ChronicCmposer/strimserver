#include <stdio.h>

#include "probe_lib.h"

int main(void) {
    printf("hermetic-llvm-probe:%d\n", probe_value());
    return 0;
}
