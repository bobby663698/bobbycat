// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah and BobbyCat contributors

//! What a plugin is allowed to be, and what it may touch.
//!
//! A plugin is a program the app did not write. It runs as a child process,
//! speaks JSON on its standard input and output, and asks the host to do
//! things: read a project, import a file, start an export. None of those
//! asks are taken on trust. This crate holds the three answers the host
//! gives before a plugin's word is acted on:
//!
//! - [`manifest`] - what the plugin says it is (`bobbycat-plugin.json`),
//!   and whether this build can run it at all.
//! - [`permissions`] - which of the API's methods its declared capabilities
//!   add up to, and which no plugin is ever given.
//! - [`paths`] - which directories on this machine those permissions name,
//!   written once as `${PROJECT}` / `${HOME}` / `${PLUGIN}` and resolved
//!   against a project the user opened.
//!
//! # Three boundaries this crate draws
//!
//! **It decides, and it starts the process.** The policy modules answer
//! "may this be done" without a child process and without a clock;
//! [`loader`] is the one place that starts the program and checks that the
//! thing on the other end of the pipe speaks the same protocol. Keeping
//! the two apart leaves the policy testable on its own.
//!
//! **It names codes, it does not own numbers.** Every refusal here carries
//! a stable string code (`path.escape`, `plugin.denied`) and no JSON-RPC
//! number. The host maps a [`paths::Reason`] to a number in one place, so
//! the wire vocabulary can change without reaching into this crate - and
//! so this crate never has to know which build of the API is listening.
//!
//! **It is not a sandbox.** A path check on the host side cannot stop a
//! child process from calling `open` itself; it stops the plugin from
//! *asking* the host to do what it may not, and it is the layer that a
//! WebAssembly plugin will inherit unchanged when the sandbox lands. The
//! child-process plugin's own isolation is the process boundary, and the
//! path check is what keeps the host's authority from becoming the
//! plugin's authority.

/// The loop between a running plugin and the host: one request line in, at
/// most one reply line out, with a cap so a plugin cannot buffer forever.
pub mod bridge;
/// The child-process loader: spawn a plugin and complete the two-frame
/// `hello` / `ready` handshake over its standard streams.
pub mod loader;
/// The plugin's own declaration: what it is called, what it asks for, and
/// whether this build's API version can run it at all.
pub mod manifest;
/// The directories a permission resolves to, and the lexical and filesystem
/// checks every one of those paths goes through before the host opens it.
pub mod paths;
/// The capability table: which methods a grant admits, and the methods no
/// plugin is ever given.
pub mod permissions;

pub use manifest::{Entry, EntryKind, Manifest, Permissions as DeclaredPermissions};
pub use paths::{Context, Denied, Kind, Reason, Root};
pub use permissions::{Capability, Grant};

/// Native Frei0r 1.x video filters.
#[cfg(any(unix, windows))]
pub mod frei0r;

/// First native CLAP offline stereo adapter.
#[cfg(any(unix, windows))]
pub mod clap;
