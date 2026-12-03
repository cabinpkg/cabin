#include <stddef.h>
#include <stdint.h>

unsigned checksum(const char* text, unsigned long length) {
  uint32_t sum = 0;
  for (size_t i = 0; i < length; ++i) {
    sum = sum * 31u + (unsigned char)text[i];
  }
  return (unsigned)(sum % 1000u);
}
