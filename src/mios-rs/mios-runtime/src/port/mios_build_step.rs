// AI-hint: The steps shell scripts of the build, the source tools and the devcontainer used to run as embedded Python.
// AI-related: automation/build.sh, tools/lib/miosd.sh, src/mios-rs/mios-tests/src/image_build.rs
//! `miosd run mios-build-step NAME [ARGS]`; without a name it lists them.
mod bakes;
mod checks;
mod compliance;
mod devcontainer;
mod early;
mod firmware;
mod hermes;
pub(super) mod media;
mod tools;

pub const TOOLS: &[crate::Tool] = &[("mios-build-step", main)];

/// A step's name and its entry point: arguments in, exit status out.
type Step = (&'static str, fn(&[String]) -> i32);

const STEPS: &[&[Step]] = &[
    bakes::STEPS,
    checks::STEPS,
    compliance::STEPS,
    devcontainer::STEPS,
    early::STEPS,
    firmware::STEPS,
    hermes::STEPS,
    media::STEPS,
    tools::STEPS,
];

fn main(args: &[String]) -> i32 {
    let mut steps = STEPS.iter().flat_map(|group| group.iter());
    let Some(name) = args.first() else {
        steps.for_each(|step| println!("{}", step.0));
        return 0;
    };
    match steps.find(|step| step.0 == name) {
        Some(step) => step.1(&args[1..]),
        None => {
            eprintln!("mios-build-step: no step named {name}");
            2
        }
    }
}
