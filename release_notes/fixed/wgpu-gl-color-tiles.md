gpui_renderer_wgpu: Keep color atlas textures in RGBA on every OpenGL driver.
Emoji and images were blank on drivers that accept BGRA textures but leave
them empty, such as the Android emulator's.
