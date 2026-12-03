#pragma once

#include <map>
#include <string>
#include <vector>

std::map<std::string, int> count_words(const std::vector<std::string>& words);
std::string banner();

extern "C" unsigned checksum(const char* text, unsigned long length);
