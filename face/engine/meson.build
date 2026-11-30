# SPDX-FileCopyrightText: 2026 buntOS contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# 얼굴 인식 엔진. Debian의 OpenCV는 pkg-config 파일을 모든 모듈을 끌어오는 메타 꾸러미(libopencv-dev)에만 넣어서, 쓰는
# 모듈의 라이브러리를 직접 찾는다. dnn은 objdetect가 안에서 쓴다.
project('buntos-face-engine', 'cpp',
  version: '0.1.0',
  license: 'GPL-3.0-or-later',
  meson_version: '>=1.0',
  default_options: ['cpp_std=c++17', 'warning_level=2', 'buildtype=release'])

cpp = meson.get_compiler('cpp')
opencv = declare_dependency(
  compile_args: ['-I/usr/include/opencv4'],
  dependencies: [
    cpp.find_library('opencv_core'),
    cpp.find_library('opencv_imgproc'),
    cpp.find_library('opencv_objdetect'),
  ])

executable('buntos-face-engine', 'face-engine.cpp',
  dependencies: [dependency('libcamera', version: '>=0.7'), opencv, dependency('threads')],
  install: true)
