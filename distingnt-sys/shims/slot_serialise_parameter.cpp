#include <cstddef>
#include <distingnt/api.h>
#include <distingnt/slot.h>
extern "C" void rust_nt_slot_serialise_parameter(const _NT_slot* self, _NT_jsonStream* stream, uint32_t index)
{
    self->serialiseParameter(*stream, index);
}
