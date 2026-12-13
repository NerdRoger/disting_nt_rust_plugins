#include <cstddef>
#include <distingnt/api.h>
#include <distingnt/slot.h>
extern "C" bool rust_nt_slot_deserialise_parameter(_NT_slot* self, _NT_jsonParse* parse, uint32_t index)
{
    return self->deserialiseParameter(*parse, index);
}
