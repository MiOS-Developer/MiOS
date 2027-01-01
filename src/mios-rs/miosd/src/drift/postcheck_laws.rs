// AI-hint: Law 3 (BOUND-IMAGES) in the drift gate; the rule itself is mios-build's, which `miosd postcheck` runs on the built image.
// AI-related: src/mios-rs/mios-build/src/postcheck.rs, automation/99-postcheck.sh, automation/98-drift-checks.sh, usr/share/mios/mios.toml

use super::audit;
use super::{Check, DriftCtx, Verdict};

pub struct BoundImagesCheck;
impl Check for BoundImagesCheck {
    fn id(&self) -> &'static str {
        "check_bound_images"
    }
    fn describe(&self) -> &'static str {
        "Assert every Quadlet has a bound-images.d/ symlink and no binding is stale (Law 3)"
    }
    fn run(&self, ctx: &DriftCtx) -> Verdict {
        audit::verdict(
            mios_build::postcheck::bound_images(&ctx.root)
                .and_then(|(count, errors)| audit::finish(count, errors, "Bound-image coverage")),
        )
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::laws::table::{run, Edit::*, SSOT};
    use super::*;

    const A: &str = "usr/lib/bootc/bound-images.d/a.container";
    const LATE: &str = "usr/share/containers/systemd/users/late.container";

    #[test]
    fn every_quadlet_is_bound_and_every_binding_has_one() {
        let base = [
            Put(SSOT, "[build.bake]\nfirstboot_tokens = [\"late\", \"\"]\n"),
            Put(
                "usr/share/containers/systemd/a.container",
                "[Container]\nImage=x\n",
            ),
            Put(LATE, "[Container]\nImage=host/late:1\n"),
            Link(A, "/usr/share/containers/systemd/a.container"),
            Put("usr/lib/bootc/bound-images.d/.gitkeep", ""),
        ];
        run(&[(&BoundImagesCheck, &base, &[
            ("bound, and pulled at first boot", &[], Ok("Bound-image coverage: 2 subject")),
            ("etc unit through a relative link", &[Put("etc/containers/systemd/e.container", ""), Link("usr/lib/bootc/bound-images.d/e.container", "../../../../etc/containers/systemd/e.container")], Ok("3 subject")),
            ("no symlink", &[Gone(A)], Err(&["a.container: no symlink in usr/lib/bootc/bound-images.d/"])),
            ("no symlink for a nested unit", &[Sub(LATE, "late:1", "x")], Err(&["late.container: no symlink"])),
            ("no symlink for a unit in a linked directory", &[Put("opt/units/far.container", "[Container]\nImage=x\n"), Link("etc/containers/systemd/linked", "../../../opt/units"), Link("etc/containers/systemd/loop", ".")], Err(&["far.container: no symlink"])),
            ("broken symlink", &[Gone(A), Link(A, "/usr/share/containers/systemd/gone.container")], Err(&["a.container: broken symlink in"])),
            ("a copy is no binding", &[Gone(A), Put(A, "")], Err(&["a.container: not a symlink in"])),
            ("stale binding", &[Link("usr/lib/bootc/bound-images.d/old.container", "x")], Err(&["old.container: stale binding in usr/lib/bootc/bound-images.d/ (no source Quadlet)"])),
            ("unit that is not text", &[Bytes(LATE, b"\xff")], Err(&["users/late.container: "])),
            ("no Quadlets", &[Gone("usr/share/containers"), Gone(A)], Err(&["no subjects examined"])),
            ("no bindings directory", &[Sub("usr/share/containers/systemd/a.container", "=x", "=late"), Gone("usr/lib/bootc")], Err(&["usr/lib/bootc/bound-images.d: No such file"])),
            ("no SSOT", &[Gone(SSOT)], Err(&["mios.toml: No such file"])),
        ])]);
    }
}
