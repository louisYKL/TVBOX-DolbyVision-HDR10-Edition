cmake_minimum_required(VERSION 3.22.1)
project(tvbox_range_cache LANGUAGES CXX)

add_library(tvbox_range_cache SHARED native_range_cache.cpp native_pcm_audio.cpp native_hevc_filter.cpp)
target_compile_features(tvbox_range_cache PRIVATE cxx_std_17)
target_compile_options(tvbox_range_cache PRIVATE -fvisibility=hidden -fno-exceptions -fno-rtti -ffp-contract=off)
target_link_options(tvbox_range_cache PRIVATE "-Wl,-z,max-page-size=16384")
