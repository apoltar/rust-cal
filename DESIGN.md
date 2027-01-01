# RustCal — Warm Editorial Ochre Design System

An ultra-fast, server-rendered scheduling design system pairing warm editorial paper surfaces, burnt amber primary actions, and crisp technical typography — implemented in pure embedded CSS (`static/app.css`) with zero external CSS frameworks.

## Color Tokens

- **Background:** `#FDFBF7` (`--bg`)
- **Surface Lowest (Cards):** `#FFFFFF` (`--surface-lowest`)
- **Surface Low (Banners / Insets):** `#FFF1EB` (`--surface-low`)
- **Surface Mid:** `#FEEAE1` (`--surface-mid`)
- **Primary (CTAs / Active Slots):** `#903F00` (`--primary`), Hover `#7A3400`
- **Primary Container / Accent:** `#B45309` (`--primary-container`)
- **Ink / On-Background:** `#231914` (`--on-bg`)
- **Muted Ink:** `#564338` (`--on-surface-variant`)
- **Border (1px Ghost Outline):** `#DDC1B3` (`--outline-variant`)
- **Success:** `#15803D` / `#DCFCE7` / `#14532D`
- **Warning (1-Time Invite / Evening Override):** `#FEF3C7` / `#78350F`
- **Error / Cancel:** `#BA1A1A` / `#FFDAD6` / `#93000A`

## Typography

- **Display / Headings:** `Plus Jakarta Sans` (fallback system sans)
- **Body / Labels:** `Rubik` (fallback system sans)
- **Timestamps / URLs / Snippets:** `Red Hat Mono` (fallback system monospace, `font-variant-numeric: tabular-nums`)

## Responsive Layout

- **Desktop (`> 900px`):** `max-width: 1160px` centered shell; 3-column booking grid (`300px | 1fr | 340px`); 2-column hybrid calendar cards and admin tables.
- **Mobile (`<= 900px`):** Single-column stacked booking flow with 2-column tap-friendly slot pills; pure-CSS 3-pill admin navigation bar (`Bookings & Links`, `Calendars & Mode`, `MCP & Agent`) with zero JS hamburger drawer; stacked mobile cards replacing wide tables.
