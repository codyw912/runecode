#![forbid(unsafe_code)]

mod acp;
mod adapters;
mod agents;
mod history;
mod host;
mod nano;
mod protocol;
mod review;

pub fn run() {
    let spec = rune::AppSpec {
        fonts: rune_theme_opencode::FONTS,
        families: ("Inter", "OpenMono"),
        setup: Some(host::setup),
        poll: Some(host::poll),
        ..rune::AppSpec::new("Rune", (1180.0, 800.0), host::Host::new, host::view)
    };
    rune::App::new(spec).run();
}
