// AI-hint: The MiOS-Xbox image build, checks and guest tools; `mios-install run NAME` or a link named after the tool runs one.
// AI-related: tools/native/mios-install/src/main.rs, usr/share/mios/mios.toml, usr/libexec/mios/win/xbox/build.py
use mios_runtime::Tool;

pub mod accounts;
pub mod answer;
pub mod base;
pub mod build;
pub mod capture;
pub mod conform;
pub mod coverage;
pub mod fetch;
pub mod fetch_parts;
pub mod identity;
pub mod image;
pub mod items;
pub mod manifest;
pub mod observe;
pub mod owner_password;
pub mod portal_home;
pub mod probe;
pub mod resolve;
pub mod resolve_uup;
pub mod resolve_vendor;
pub mod setup_script;
pub mod shell;
pub mod spec;
pub mod stage;
#[cfg(test)]
pub(crate) mod testing;
pub mod value;
pub mod winrm;
pub mod worker;
pub mod wt;
pub mod xml;

pub const ALL: &[&[Tool]] = &[
    accounts::TOOLS,
    answer::TOOLS,
    base::TOOLS,
    build::TOOLS,
    capture::TOOLS,
    conform::TOOLS,
    coverage::TOOLS,
    fetch::TOOLS,
    fetch_parts::TOOLS,
    identity::TOOLS,
    image::TOOLS,
    items::TOOLS,
    manifest::TOOLS,
    observe::TOOLS,
    owner_password::TOOLS,
    portal_home::TOOLS,
    probe::TOOLS,
    resolve::TOOLS,
    resolve_uup::TOOLS,
    resolve_vendor::TOOLS,
    setup_script::TOOLS,
    shell::TOOLS,
    spec::TOOLS,
    stage::TOOLS,
    winrm::TOOLS,
    worker::TOOLS,
    wt::TOOLS,
    xml::TOOLS,
];

/// Run the tool the program's own name or `run NAME` asks for; None leaves the call to mios-install.
pub fn dispatch(args: &[String]) -> Option<i32> {
    let tools = || ALL.iter().flat_map(|tools| tools.iter());
    let find = |name: &str| tools().find(|tool| tool.0 == name);
    let own = args.first()?.rsplit('/').next().unwrap_or_default();
    if let Some(tool) = find(own) {
        return Some(tool.1(&args[1..]));
    }
    if args.get(1).map(String::as_str) != Some("run") {
        return None;
    }
    let Some(name) = args.get(2) else {
        for tool in tools() {
            println!("{}", tool.0);
        }
        return Some(0);
    };
    match find(name) {
        Some(tool) => Some(tool.1(&args[3..])),
        None => {
            eprintln!("mios-install run: no tool named {name}");
            Some(2)
        }
    }
}
