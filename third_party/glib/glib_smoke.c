#include <glib.h>
#include <stdio.h>

int main(void) {
    GHashTable *table = g_hash_table_new_full(g_str_hash, g_str_equal, g_free, NULL);
    g_hash_table_insert(table, g_strdup("alpha"), GINT_TO_POINTER(7));
    g_hash_table_insert(table, g_strdup("beta"), GINT_TO_POINTER(35));
    gpointer value = g_hash_table_lookup(table, "beta");
    GRegex *regex = g_regex_new("^a(l)pha$", 0, 0, NULL);
    gboolean matched = g_regex_match(regex, "alpha", 0, NULL);
    gboolean thread_ok = g_thread_self() != NULL;
    char *summary = g_strdup_printf(
        "glib-smoke:%d:%d:%d",
        GPOINTER_TO_INT(value),
        matched ? 1 : 0,
        thread_ok ? 1 : 0);
    puts(summary);
    g_free(summary);
    g_regex_unref(regex);
    g_hash_table_unref(table);
    return 0;
}
