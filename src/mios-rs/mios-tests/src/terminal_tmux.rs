// AI-hint: Tests of the terminal and Tmux OS, one file per topic.
// AI-related: src/mios-rs/mios-tests/src/support.rs, usr/share/mios/mios.toml
mod agent_tui;
mod menus;
mod monitors;
mod tmux_os;
mod web_terminal;

pub const NO_NAMESPACE: &str = "no private mount namespace here";
/// The unshare options for a mount namespace of user 1000, whoever runs the tests.
const SPACE: [&str; 4] = ["-m", "--map-user=1000", "--map-group=1000", "--keep-caps"];
/// Shell lines for that namespace: the stand-ins in $D/usr/bin and $D/usr/libexec lie before the system's programs.
pub const OWN_PROGRAMS: &str = "for d in bin libexec; do
    mkdir -p $D/old/$d $D/usr/$d; mount --rbind /usr/$d $D/old/$d
    ln -s $D/old/$d/* $D/usr/$d 2>/dev/null || true; mount --bind $D/usr/$d /usr/$d
done";
