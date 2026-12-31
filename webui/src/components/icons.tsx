/** Stroke icons shared by the shell. One grid (16), one weight, `currentColor`. */
import type { ComponentChildren } from 'preact';

function Icon({ size = 16, children }: { size?: number; children: ComponentChildren }) {
  return <svg width={size} height={size} viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4"
    stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">{children}</svg>;
}

export const ChevronDown = ({ size = 12 }: { size?: number }) => <Icon size={size}><path d="m4 6 4 4 4-4" /></Icon>;
export const ChevronRight = ({ size = 12 }: { size?: number }) => <Icon size={size}><path d="m6 4 4 4-4 4" /></Icon>;
export const SearchIcon = ({ size = 14 }: { size?: number }) => <Icon size={size}><circle cx="7" cy="7" r="4.2" /><path d="m10.2 10.2 3.3 3.3" /></Icon>;
export const ArrowLeft = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M13 8H3M7.2 3.8 3 8l4.2 4.2" /></Icon>;
export const BranchIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><circle cx="4.5" cy="3.5" r="1.8" /><circle cx="4.5" cy="12.5" r="1.8" /><circle cx="11.5" cy="6.5" r="1.8" /><path d="M4.5 5.3v5.4M11.5 8.3c0 2.2-2.2 2.4-4.2 3" /></Icon>;
export const PencilIcon = ({ size = 14 }: { size?: number }) => <Icon size={size}><path d="m10.4 3.1 2.5 2.5-7.4 7.4-3 .5.5-3z" /></Icon>;
export const TargetIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><circle cx="8" cy="8" r="5.5" /><circle cx="8" cy="8" r="2" /></Icon>;
export const CompressIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M8 2v4M6 4.3 8 6.2l2-1.9M8 14v-4M6 11.7l2-1.9 2 1.9M3 8h10" /></Icon>;
export const CopyIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><rect x="5" y="5" width="8" height="8" rx="1.5" /><path d="M3 10.5V4.2C3 3.5 3.5 3 4.2 3h6.3" /></Icon>;
export const SparklesIcon = ({ size = 16 }: { size?: number }) => <svg width={size} height={size} viewBox="0 0 16 16" fill="currentColor" aria-hidden="true">
  <path d="M8 1.3l1.15 3.1a2 2 0 0 0 1.2 1.2L13.4 6.8l-3.05 1.15a2 2 0 0 0-1.2 1.2L8 12.2 6.85 9.15a2 2 0 0 0-1.2-1.2L2.6 6.8l3.05-1.2a2 2 0 0 0 1.2-1.2z" />
  <path d="M12.7 10.4l.5 1.35.5-1.35 1.35-.5-1.35-.5-.5-1.35-.5 1.35-1.35.5z" />
</svg>;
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
export const ReviewIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M4 1.8h5L12.6 5.4v8.8H4zM8.3 5.5v3.4M6.6 7.2H10M6.6 11.3H10" /></Icon>;
export const ChatIcon = ({ size = 14 }: { size?: number }) => <Icon size={size}><path d="M2.5 3.5h11v7.6H7.2L4.4 13.4v-2.3H2.5z" /></Icon>;
export const GearIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="m7.1 1-.5 2.2a4.8 4.8 0 0 0-1.8 1l-2-1L1.4 5.6l1.7 1.4a4.8 4.8 0 0 0 0 2l-1.7 1.4 1.4 2.4 2-.6a4.8 4.8 0 0 0 1.8 1l.5 2.2h2.8l.5-2.2a4.8 4.8 0 0 0 1.8-1l2 .6 1.4-2.4-1.7-1.4a4.8 4.8 0 0 0 0-2l1.7-1.4-1.4-2.4-2 .6a4.8 4.8 0 0 0-1.8-1L9.9 1z" /><circle cx="8" cy="8" r="2" /></Icon>;
export const PhoneIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><rect x="4.4" y="1.6" width="7.2" height="12.8" rx="1.6" /><path d="M7 12.2h2" /></Icon>;
export const BellIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M8 2.3c-2.3 0-3.9 1.7-3.9 3.9v2.3l-1.2 1.8h10.2l-1.2-1.8V6.2c0-2.2-1.6-3.9-3.9-3.9zM6.4 12.3a1.7 1.7 0 0 0 3.2 0" /></Icon>;
export const ChipIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><rect x="4" y="4" width="8" height="8" rx="1.2" /><path d="M6.5 1.6v2.4M9.5 1.6v2.4M6.5 12v2.4M9.5 12v2.4M1.6 6.5H4M1.6 9.5H4M12 6.5h2.4M12 9.5h2.4" /></Icon>;
export const PuzzleIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M3 4h3V3a2 2 0 0 1 4 0v1h3v3h.5a1.5 1.5 0 0 1 0 3H13v3H9.5v-.5a1.5 1.5 0 0 0-3 0v.5H3z" /></Icon>;
export const PackageIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M8 1.8 14 4.9v6.2l-6 3.1-6-3.1V4.9zM2 4.9 8 8l6-3.1M8 8v6.2" /></Icon>;
export const ShieldIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M8 1.8 13 4v3.6c0 3-2 5.3-5 6.6-3-1.3-5-3.6-5-6.6V4z" /></Icon>;
export const SyncIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M5.3 2.2 2.6 5l2.7 2.8M2.6 5h10.8M10.7 13.8l2.7-2.8-2.7-2.8M13.4 11H2.6" /></Icon>;
export const TerminalIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><rect x="1.8" y="2.8" width="12.4" height="10.4" rx="2" /><path d="m4.5 6 2.3 2-2.3 2M8.5 10.2h3" /></Icon>;
export const DiffIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><circle cx="4.5" cy="3.6" r="1.7" /><circle cx="4.5" cy="12.4" r="1.7" /><circle cx="11.5" cy="6.5" r="1.7" /><path d="M4.5 5.3v5.4M11.5 8.2c0 2.2-2.2 2.4-4.2 3" /></Icon>;
export const PlusIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M8 3v10M3 8h10" /></Icon>;
export const CheckIcon = ({ size = 14 }: { size?: number }) => <Icon size={size}><path d="m3.5 8.5 3 3 6-7" /></Icon>;
export const MaximizeIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M9.5 2.5h4v4M6.5 13.5h-4v-4M13.5 2.5l-4.5 4.5M2.5 13.5 7 9" /></Icon>;
export const RestoreIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M13 7H9V3M3 9h4v4M9 7l4.5-4.5M7 9l-4.5 4.5" /></Icon>;
export const RefreshIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M13.3 8a5.3 5.3 0 1 1-1.5-3.7M13.5 2v3h-3" /></Icon>;
export const SplitIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><rect x="1.8" y="2.8" width="12.4" height="10.4" rx="2" /><path d="M8 2.8v10.4" /></Icon>;
export const MinusIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M3 8h10" /></Icon>;
export const UndoIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M5.5 3 2.6 5.9l2.9 2.9M2.6 5.9h6.7a3.6 3.6 0 0 1 0 7.2H6" /></Icon>;
export const OpenIcon = ({ size = 16 }: { size?: number }) => <Icon size={size}><path d="M5 11 11.5 4.5M6.5 4.5h5v5" /></Icon>;
