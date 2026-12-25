// AI-hint: Tests of the Portal pages and app, as one table of cases gathered from the files in portal/.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
use crate::support::*;

mod build_and_launch;
mod product_browser;
mod product_pages;
mod served_pages;
mod settings_page;
mod windows_pack;

#[test]
fn portal() {
    let cases: [&[Case]; 6] = [
        build_and_launch::CASES,
        product_browser::CASES,
        product_pages::CASES,
        served_pages::CASES,
        settings_page::CASES,
        windows_pack::CASES,
    ];
    table(&cases.concat());
}
