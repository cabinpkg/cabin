#include <cstdio>
#include <string>
#include <vector>

#include "words.h"

int main() {
  const std::vector<std::string> words{"pch", "build", "pch", "fast"};
  std::printf("%s\n", banner().c_str());
  for (const auto& [word, count] : count_words(words)) {
    std::printf("%s %d\n", word.c_str(), count);
  }
  const std::string joined = "pch build pch fast";
  std::printf("checksum %u\n", checksum(joined.data(), joined.size()));
}
