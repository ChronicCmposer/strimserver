#include <obs-module.h>

OBS_DECLARE_MODULE()

static const char *strimserver_output_get_name(void *type_data)
{
    (void)type_data;
    return "Strimserver Output";
}

static struct obs_output_info strimserver_output_info = {
    .id = "strimserver_output",
    .flags = OBS_OUTPUT_AV,
    .get_name = strimserver_output_get_name,
};

bool obs_module_load(void)
{
    obs_register_output(&strimserver_output_info);
    return true;
}

void obs_module_unload(void)
{
}
