/** Stroke icons shared by the shell. One grid (16), one weight, `currentColor`. */
import type { ComponentChildren } from 'preact';

function Icon({ size = 16, children }: { size?: number; children: ComponentChildren }) {
  return <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4"
    stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{children}</svg>;
}

export const ChevronDown = ({ size = 12 }: { size?: number }) => <Icon size={size}><path d="m4 6 4 4 4-4" /></Icon>;
export const ArrowUp = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M8 13V3M3.8 7.2 8 3l4.2 4.2" /></Icon>;
export const ArrowDown = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M8 3v10M3.8 8.8 8 13l4.2-4.2" /></Icon>;
export const CloseIcon = ({ size = 14 }: { size?: number }) => <Icon size={size}><path d="m4 4 8 8M12 4l-8 8" /></Icon>;
export const MenuIcon = ({ size = 18 }: { size?: number }) => <Icon size={size}><path d="M2.5 5h11M2.5 11h7" /></Icon>;
export const ListIcon = ({ size = 14 }: { size?: number }) => <Icon size={size}><path d="M2.5 4h11M2.5 8h11M2.5 12h7" /></Icon>;
/** The panel this opens sits on the right. */
export const RightPanelIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><rect x="1.8" y="2.8" width="12.4" height="10.4" rx="2.2" /><path d="M10 2.8v10.4" /></Icon>;
export const InfoIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><circle cx="8" cy="8" r="6" /><path d="M8 7.4v3.4M8 5.1v.1" /></Icon>;
export const WarningIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M8 2.4 14.2 13H1.8zM8 6.6v3M8 11.3v.1" /></Icon>;
export const ErrorIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><circle cx="8" cy="8" r="6" /><path d="M8 4.9v3.6M8 10.8v.1" /></Icon>;
export const SuccessIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><circle cx="8" cy="8" r="6" /><path d="m5.4 8.2 1.8 1.8 3.5-3.8" /></Icon>;
export const ScheduleIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><circle cx="8" cy="8" r="6" /><path d="M8 4.8V8l2.3 1.4" /></Icon>;
export const FolderIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M1.8 4.2c0-.7.5-1.2 1.2-1.2h2.8l1.5 1.6H13c.7 0 1.2.5 1.2 1.2v6c0 .7-.5 1.2-1.2 1.2H3c-.7 0-1.2-.5-1.2-1.2z" /></Icon>;
export const FileIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M4 1.8h5L12.6 5.4v8.8H4zM9 1.8v3.6h3.6" /></Icon>;
export const DownloadIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M8 2.5v7.6M4.8 7 8 10.2 11.2 7M2.8 13.3h10.4" /></Icon>;
export const ChatIcon = ({ size = 14 }: { size?: number }) => <Icon size={size}><path d="M2.5 3.5h11v7.6H7.2L4.4 13.4v-2.3H2.5z" /></Icon>;
