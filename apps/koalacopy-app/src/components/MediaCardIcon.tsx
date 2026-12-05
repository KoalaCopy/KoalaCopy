interface Props {
  size?: number;
  strokeWidth?: number;
  className?: string;
}

/** Camera media silhouette, consistent with the application's outline icon set. */
export function MediaCardIcon({
  size = 24,
  strokeWidth = 1.7,
  className,
}: Props) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={strokeWidth}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={className}
      aria-hidden="true"
    >
      <path d="M8 3h10a1 1 0 0 1 1 1v16a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1V6l3-3Z" />
      <path d="M9 3v5h7V3M12.5 3v5M8 13h8v5H8z" />
    </svg>
  );
}
