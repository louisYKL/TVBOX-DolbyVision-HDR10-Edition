cmake_minimum_required(VERSION 3.22.1)
project(tvbox_range_cache LANGUAGES CXX)

add_library(tvbox_range_cache SHARED native_range_cache.cpp native_pcm_audio.cpp native_hevc_filter.cpp
        native_ass_track.cpp native_pgs_bitmap.cpp native_stream_markers.cpp)
target_link_libraries(tvbox_range_cache PRIVATE jnigraphics)
target_compile_features(tvbox_range_cache PRIVATE cxx_std_17)
target_compile_options(tvbox_range_cache PRIVATE -fvisibility=hidden -fno-exceptions -fno-rtti -ffp-contract=off)
target_link_options(tvbox_range_cache PRIVATE "-Wl,-z,max-page-size=16384")

if(ANDROID_ABI STREQUAL "armeabi-v7a")
    target_compile_options(tvbox_range_cache PRIVATE -mfpu=neon)
endif()
