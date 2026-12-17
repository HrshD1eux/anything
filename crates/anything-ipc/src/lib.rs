pub mod pipe;
pub mod proto;

pub use pipe::{connect_and_send, PipeServer};
pub use proto::{
    IpcDiskUsageEntry, IpcDupeMode, IpcDuplicateGroup, IpcDuplicateItem, IpcExportFormat,
    IpcRequest, IpcResponse, IpcRow, IpcSearchModes, IpcSortDir, IpcSortField,
    IPC_PROTOCOL_VERSION, PIPE_NAME,
};
