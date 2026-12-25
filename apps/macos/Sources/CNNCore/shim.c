// 空编译单元，保证 SwiftPM 将 CNNCore 识别为合法 C 目标。
int nn_core_shim_anchor(void) { return 0; }
