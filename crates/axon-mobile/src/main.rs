//! Axon 移动端桌面预览入口。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    axon_mobile_lib::run();
}
