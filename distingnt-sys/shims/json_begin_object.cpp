#include <cstddef>
#include <distingnt/api.h>
#include <distingnt/serialisation.h>
extern "C" bool rust_nt_json_begin_object(_NT_jsonParse* self) { return self->beginObject(); }
