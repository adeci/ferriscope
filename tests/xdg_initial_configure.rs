//! GPU integration test for the `xdg_toplevel` initial configure timing.
//!
//! Per xdg-shell, the compositor must wait for a toplevel's initial bufferless
//! `wl_surface.commit` before sending its first `xdg_surface.configure`, even
//! if the client sends pre-commit state requests such as `set_maximized` or
//! `set_fullscreen`.
//!
//! `#[ignore]`d: needs a render node. Run with:
//!
//! ```text
//! cargo test -p ferriscope --test xdg_initial_configure -- --ignored --test-threads=1
//! ```

use std::{os::unix::net::UnixStream, time::Duration};

use ferriscope::{Compositor, CompositorConfig};
use wayland_client::{
	Connection, Dispatch, QueueHandle, delegate_noop,
	globals::{GlobalListContents, registry_queue_init},
	protocol::{wl_compositor, wl_registry, wl_surface},
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const WIDTH: i32 = 320;
const HEIGHT: i32 = 240;
const READY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Default)]
struct State {
	configures: usize,
	size: Option<(i32, i32)>,
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_surface::WlSurface);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
	fn event(
		_: &mut Self,
		_: &wl_registry::WlRegistry,
		_: wl_registry::Event,
		_: &GlobalListContents,
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
	}
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for State {
	fn event(
		_: &mut Self,
		base: &xdg_wm_base::XdgWmBase,
		event: xdg_wm_base::Event,
		_: &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let xdg_wm_base::Event::Ping { serial } = event {
			base.pong(serial);
		}
	}
}

impl Dispatch<xdg_surface::XdgSurface, ()> for State {
	fn event(
		state: &mut Self,
		surface: &xdg_surface::XdgSurface,
		event: xdg_surface::Event,
		_: &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let xdg_surface::Event::Configure { serial } = event {
			surface.ack_configure(serial);
			state.configures += 1;
		}
	}
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for State {
	fn event(
		state: &mut Self,
		_: &xdg_toplevel::XdgToplevel,
		event: xdg_toplevel::Event,
		_: &(),
		_: &Connection,
		_: &QueueHandle<Self>,
	) {
		if let xdg_toplevel::Event::Configure { width, height, .. } = event {
			state.size = Some((width, height));
		}
	}
}

struct CompositorGuard(Option<Compositor>);

impl CompositorGuard {
	fn stop(mut self) {
		if let Some(compositor) = self.0.take() {
			compositor.stop().expect("stop compositor");
		}
	}
}

impl Drop for CompositorGuard {
	fn drop(&mut self) {
		if let Some(compositor) = self.0.take() {
			let _ = compositor.stop();
		}
	}
}

#[test]
#[ignore = "requires a GPU render node"]
fn a_toplevel_waits_for_its_initial_commit_before_configuring() {
	let config = CompositorConfig {
		width: WIDTH as u32,
		height: HEIGHT as u32,
		xwayland: false,
		command: None,
		..CompositorConfig::default()
	};
	let (compositor, handles) = Compositor::launch(config).expect("launch compositor");
	let guard = CompositorGuard(Some(compositor));
	let ready = handles.ready.recv_timeout(READY_TIMEOUT).expect("ready handshake");

	let socket = UnixStream::connect(ready.runtime_dir.join(&ready.wayland_display)).expect("connect");
	let conn = Connection::from_socket(socket).expect("wayland connection");
	let (globals, mut queue) = registry_queue_init::<State>(&conn).expect("registry");
	let qh = queue.handle();
	let mut state = State::default();

	let wl_compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ()).expect("wl_compositor");
	let wm_base: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ()).expect("xdg_wm_base");

	let surface = wl_compositor.create_surface(&qh, ());
	let xdg_surface = wm_base.get_xdg_surface(&surface, &qh, ());
	let toplevel = xdg_surface.get_toplevel(&qh, ());

	// Two roundtrips: the first dispatches `get_toplevel` and runs the focus
	// pass in `post_dispatch`; the second flushes anything queued after the
	// first sync reply.
	queue.roundtrip(&mut state).expect("roundtrip after get_toplevel");
	queue.roundtrip(&mut state).expect("post-dispatch roundtrip");
	assert_eq!(state.configures, 0, "configure arrived before the initial commit");

	// State requests sent before the initial commit must also wait for it.
	toplevel.set_maximized();
	toplevel.set_fullscreen(None);
	queue
		.roundtrip(&mut state)
		.expect("roundtrip after pre-commit requests");
	queue
		.roundtrip(&mut state)
		.expect("post-dispatch roundtrip after pre-commit requests");
	assert_eq!(
		state.configures, 0,
		"pre-commit maximize/fullscreen triggered a configure before the initial commit"
	);

	// The initial bufferless commit produces the first configure with the
	// output size.
	surface.commit();
	queue.roundtrip(&mut state).expect("roundtrip after initial commit");
	assert_eq!(state.configures, 1, "initial commit did not produce a single configure");
	assert_eq!(state.size, Some((WIDTH, HEIGHT)));

	// Once configured, explicit client requests still receive a configure reply.
	toplevel.set_maximized();
	queue
		.roundtrip(&mut state)
		.expect("roundtrip after post-commit maximize");
	assert_eq!(
		state.configures, 2,
		"set_maximized after initial configure did not produce a configure"
	);

	drop(handles);
	guard.stop();
}
