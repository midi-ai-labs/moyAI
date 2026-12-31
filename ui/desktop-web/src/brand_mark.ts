/** The moyAI mark in one colour. It follows the text colour, so it works on light and dark. */
export function brandMark(className: string): string {
  return `<svg class="${className}" viewBox="0 144 512 226" aria-hidden="true" focusable="false">
    <g fill="none" stroke="currentColor" stroke-width="42" stroke-linecap="round" stroke-linejoin="round">
      <path d="M222 209c0-23-19-40-44-40H88c-37 0-66 29-66 66v48c0 37 29 66 66 66h90c25 0 44-17 44-40"/>
      <path d="M290 209c0-23 19-40 44-40h90c37 0 66 29 66 66v48c0 37-29 66-66 66h-90c-25 0-44-17-44-40"/>
    </g>
    <path fill="currentColor" d="M163 241h186v33H163z"/>
    <circle fill="currentColor" cx="163" cy="257" r="31"/>
    <circle fill="currentColor" cx="349" cy="257" r="31"/>
  </svg>`;
}
