# PurrfectMic — Guía de marca (compacta)

## 1. El logo
- **Idea**: la **P** de PurrfectMic en un solo trazo continuo; dentro del bowl, una onda de voz simétrica dibuja una “m” y deja un hueco inferior con forma de corazón redondeado. Ronroneo + pulso + voz limpia, sin gato ni huella literales.
- **Versiones**: horizontal (principal) · apilada · solo símbolo · solo wordmark · corte pequeño para 16–24 px.
- **Masters**: `masters/` (SVG, un color, sin texto vivo ni trazos). El resto de archivos son variantes exportadas.
- **Wordmark**: Space Grotesk Bold (SIL Open Font License 1.1) convertido a curvas; no requiere la fuente instalada. No lo reescribas con la fuente.

## 2. Espacio de respeto
Deja alrededor del logo una zona libre de **1 × el grosor del trazo del bowl de la P** (26 unidades en el símbolo de 256; ≈ 10 % de su caja). La zona escala con el logo: nunca uses una distancia fija. En el lockup horizontal, añade al menos esa misma medida entre el símbolo y el wordmark si compones una nueva disposición.

## 3. Tamaño mínimo
| Versión | Pantalla | Impresión |
|---|---|---|
| Horizontal | 110 px de ancho | 28 mm |
| Apilada | 80 px de ancho | 20 mm |
| Solo wordmark | 80 px de ancho | 20 mm |
| Símbolo | 24 px; usar `-small` / `favicon` desde 16 px | 6 mm |

Para favicon y tamaños ≤ 24 px usa siempre `purrfectmic-symbol-small.svg` (trazos más firmes y caja más ajustada) o los PNG de `web/`.

## 4. Color
| Nombre | HEX | RGB | CMYK aprox. | Pantone (aprox., verificar) |
|---|---|---|---|---|
| Menta (acento) | `#5CE6C8` | 92, 230, 200 | 60 / 0 / 13 / 10 | 3385 C |
| Tinta oscura | `#101417` | 16, 20, 23 | 30 / 13 / 0 / 91 | Black 6 C |
| Blanco cálido | `#F1F4F4` | 241, 244, 244 | 0 / 0 / 0 / 4 | Papel blanco |
| Gris texto | `#9AA3A9` | 154, 163, 169 | 9 / 4 / 0 / 34 | Cool Gray 6 C |

Los CMYK y Pantone son referencias de partida: para impresión, iguala contra una prueba física.

**Combinaciones aprobadas**
- Tema oscuro (principal en app): símbolo menta `#5CE6C8` + wordmark `#F1F4F4` sobre `#101417` → `*-color-dark.svg`.
- Tema claro: símbolo menta `#5CE6C8` + wordmark tinta `#101417` sobre blanco o `#F1F4F4` → `*-color-light.svg`.
- Un color: todo tinta `#101417` sobre claro (`*-ink.svg`, `*-black.svg`), todo blanco sobre oscuro (`*-white.svg`), todo menta (`*-mono-5ce6c8.svg`).
- Icono de app: símbolo menta sobre baldosa oscura `#101417` (redondeo 22,5 %). Favicon: símbolo en tinta sobre fondo transparente/claro.

No pongas menta sobre blanco en tamaños pequeños (contraste insuficiente); usa tinta.

## 5. Tipografía
- **Logo**: Space Grotesk Bold en curvas (wordmark y lockups ya trazados).
- **Interfaz y textos**: IBM Plex Sans (OFL) en la app; alternativas del sistema: `system-ui, -apple-system, "Segoe UI", Roboto, sans-serif`.
- **Titulares web/marketing**: Space Grotesk Bold; cuerpo: IBM Plex Sans Regular/Medium.
- Límite recomendado: dos familias (Space Grotesk + IBM Plex Sans).

## 6. Usos incorrectos
No estirar ni aplastar · no recolorear fuera de la paleta · no rotar ni inclinar · no añadir sombras, contornos, degradados ni brillos · no separar el símbolo del wordmark ni cambiar su proporción o espacio en los lockups · no reescribir “PurrfectMic” con otra fuente o mayúsculas distintas · no usar el icono sobre fotos con ruido sin baldosa oscura · no usar el corte grande a 16 px · no reconvertir los SVG a trazos.

## 7. Archivos
- `masters/` — fuentes de verdad en SVG (símbolo, símbolo pequeño, wordmark, horizontal, apilado).
- `svg/` — variantes de color, un color, blanco/negro, cuadrado, favicon y app icon.
- `web/` — `favicon.ico`, `favicon.svg`, PNG 16/32/48/180/192/512, maskable, `site.webmanifest` y `head-snippet.html`.
- `png/` — exportaciones PNG grandes con fondo transparente.
- `presentation/` — tablero final HTML y diapositivas PNG (`slides/`).
- `presentation/spec.json` — datos usados para regenerar el tablero con `presentation_board.py`.

## 8. Notas
- Este kit no garantiza registrabilidad: se recomienda una búsqueda de marca registrada y de similitud visual antes del uso comercial.
- Créditos de fuentes: Space Grotesk (Florian Karsten, SIL OFL 1.1); IBM Plex Sans (IBM, SIL OFL 1.1).
