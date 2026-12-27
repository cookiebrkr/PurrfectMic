# PurrfectMic — Kit de marca (Purr P)

Marca final aprobada: **Purr P** (ronda 4, variante dy8).

## Contenido
- `masters/` — 5 SVG maestros en negro, sin texto vivo ni trazos (`<text>` ausente), con huecos reales (`fill-rule="evenodd"`).
- `svg/` — variantes exportadas: color claro/oscuro, tinta, blanco, negro, menta, cuadrado, favicon y app icon.
- `web/` — set completo de iconos web/PWA + `head-snippet.html` + `site.webmanifest`.
- `png/` — PNG grandes con transparencia.
- `presentation/purrfectmic-board.html` y `presentation/slides/slide-01..05.png` — tablero final.
- `guidelines.md` — guía de uso compacta en español.

## Verificación
- `masters/purrfectmic-symbol.svg`: 1 color, 34 anclas, sin trazos, audit 100/100. Render comparado contra el boceto aprobado: diferencia media 0,16/255 (solo antialias).
- `masters/purrfectmic-symbol-small.svg`: corte pequeño (trazos más firmes y caja ajustada), audit 100/100.
- `masters/purrfectmic-wordmark.svg`: Space Grotesk Bold en curvas, sin `<text>`; audit 98/100 (solo aviso informativo de complejidad normal en tipografía).
- `masters/purrfectmic-horizontal.svg` y `masters/purrfectmic-stacked.svg`: audit 99/100 (aviso informativo de anclas de texto).
- Iconos probados a 16/24/32/48 px; favicon/app icon renderizan bien.

## Pendiente / notas
- Iconos de la app Linux y entrada de escritorio actualizados a Purr P (`assets/`); la ventana usa `xdg_app_id = purrfectmic`. Los artefactos/instalador de Windows siguen pendientes de migración.
- CMYK/Pantone son aproximaciones; verificar con prueba física antes de imprimir.
- Recomendada búsqueda de marca registrada antes de uso comercial.
