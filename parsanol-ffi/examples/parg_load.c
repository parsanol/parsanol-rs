/*
 * Working C consumer of parsanol_parg_load: verify an artifact through
 * the path every parse takes, without parsing input.
 *
 * Build (after `cargo build -p parsanol-ffi --release`):
 *   cc examples/parg_load.c -I include \
 *      -o parg_load -L ../target/release -lparsanol
 *   LD_LIBRARY_PATH=../target/release ./parg_load demo.artifact.json
 *
 * Exit status 0 = verified (the load wire printed); 1 = rejected
 * (parsanol_c_last_error printed); 2 = usage/IO error.
 */
#include <parsanol.h>

#include <stdio.h>
#include <stdlib.h>

static char *read_file(const char *path) {
    FILE *file = fopen(path, "rb");
    if (!file) return NULL;
    if (fseek(file, 0, SEEK_END) != 0) { fclose(file); return NULL; }
    long size = ftell(file);
    if (size < 0) { fclose(file); return NULL; }
    rewind(file);
    char *text = malloc((size_t)size + 1);
    if (!text) { fclose(file); return NULL; }
    if (fread(text, 1, (size_t)size, file) != (size_t)size) {
        fclose(file);
        free(text);
        return NULL;
    }
    text[size] = '\0';
    fclose(file);
    return text;
}

int main(int argc, char **argv) {
    if (argc != 2) {
        fprintf(stderr, "usage: %s <artifact.json>\n", argv[0]);
        return 2;
    }
    char *envelope = read_file(argv[1]);
    if (!envelope) {
        fprintf(stderr, "cannot read %s\n", argv[1]);
        return 2;
    }
    char *wire = parsanol_parg_load(envelope);
    if (!wire) {
        fprintf(stderr, "rejected: %s\n", parsanol_c_last_error());
        free(envelope);
        return 1;
    }
    printf("%s\n", wire);
    parsanol_parg_free(wire);
    free(envelope);
    return 0;
}
