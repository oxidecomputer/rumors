/// ## A node is a server *and* a client
///
/// ### Dialing other nodes
mod dial;

/// ### Serving incoming connections
mod serve;

/// ## Starting the node
mod start;

/// ## Stopping the node
///
/// ### Preserving "identity space" during retirement
mod retire;

/// ### It is now safe to turn off your computer
mod shutdown;
