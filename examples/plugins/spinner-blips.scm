;;; intron default plugin: spinner-blips v3
;;;
;;; An orange firework: one sweep left, one sweep right on a sixteen-cell
;;; strip. The head glyph twinkles, the trail glyphs vary, and the colour fades
;;; through dark orange nuances. The orange comes from `(host/palette)`, so the
;;; animation follows `,set colorOrange`. Changing the palette live takes effect
;;; when the plugin reloads or intron restarts.
;;;
;;; This is the default intron appearance and a worked example of a Scheme
;;; plugin.

(define blip-width 16)
(define blip-trail 8)
(define blip-blank 3)
(define blip-sweeps 1)
(define blip-cycle-hold 5)
;; Fallbacks for an interpreter without a palette (or an older host); the
;; setup below replaces both with shades derived from the configured orange.
(define trail-colors
  '("#fab283" "#e8a077" "#d28c66" "#b97654" "#9c6042" "#7d4a32" "#5f3725" "#3f2518"))
(define inactive-color "#2a1a12")
(define head-glyphs '("✦" "✧" "✶" "✷"))
(define trail-glyphs '("∗" "⋆" "·"))

(define (range count)
  (let loop ((index (- count 1)) (out '()))
    (if (< index 0)
        out
        (loop (- index 1) (cons index out)))))

(define (nth items index)
  (if (= index 0)
      (car items)
      (nth (cdr items) (- index 1))))

(define (glyph head direction cell)
  (let scan ((distance 0))
    (cond
      ((= distance blip-trail) "·")
      ((= (- head (* direction distance)) cell)
       (if (= distance 0)
           (nth head-glyphs (mod (+ head direction) 4))
           (nth trail-glyphs (mod (+ (- distance 1) (abs head)) 3))))
      (else (scan (+ distance 1))))))

(define (frame head direction)
  (let loop ((cell 0) (out ""))
    (if (= cell blip-width)
        out
        (loop (+ cell 1) (string-append out (glyph head direction cell))))))

(define (frame-colors head direction)
  (let loop ((cell 0) (out '()))
    (if (= cell blip-width)
        (reverse out)
        (loop
          (+ cell 1)
          (cons
            (let scan ((distance 0))
              (cond
                ((= distance blip-trail) inactive-color)
                ((= (- head (* direction distance)) cell)
                 (nth trail-colors distance))
                (else (scan (+ distance 1)))))
            out)))))

(define (append-frame frames frame)
  (append frames (list frame)))

(define (sweep direction frames colors)
  (let* ((heads (if (= direction -1)
                    (reverse (range blip-width))
                    (range blip-width)))
         (first
           (let loop ((heads heads) (frames frames) (colors colors))
             (if (null? heads)
                 (cons frames colors)
                 (loop (cdr heads)
                       (append-frame frames (frame (car heads) direction))
                       (append colors (frame-colors (car heads) direction))))))
         (frames-1 (car first))
         (colors-1 (cdr first))
         (after
           (let loop ((step 1) (frames frames-1) (colors colors-1))
             (if (> step blip-trail)
                 (cons frames colors)
                 (let ((head (if (= direction -1)
                                 (- step)
                                 (+ blip-width -1 step))))
                   (loop (+ step 1)
                         (append-frame frames (frame head direction))
                         (append colors (frame-colors head direction)))))))
         (frames-2 (car after))
         (colors-2 (cdr after))
         (off (if (= direction -1)
                  (- blip-trail)
                  (+ blip-width -1 blip-trail))))
    (let loop ((blank 0) (frames frames-2) (colors colors-2))
      (if (= blank blip-blank)
          (cons frames colors)
          (loop (+ blank 1)
                (append-frame frames (frame off direction))
                (append colors (frame-colors off direction)))))))

(define (build)
  (let* ((left
           (let loop ((pass 0) (frames '()) (colors '()))
             (if (= pass blip-sweeps)
                 (cons frames colors)
                 (let ((next (sweep -1 frames colors)))
                   (loop (+ pass 1) (car next) (cdr next))))))
         (frames (car left))
         (colors (cdr left))
         (right
           (let loop ((pass 0) (frames frames) (colors colors))
             (if (= pass blip-sweeps)
                 (cons frames colors)
                 (let ((next (sweep 1 frames colors)))
                   (loop (+ pass 1) (car next) (cdr next))))))
         (frames (car right))
         (colors (cdr right)))
    (let loop ((hold 0) (frames frames) (colors colors))
      (if (= hold blip-cycle-hold)
          (cons frames colors)
          (loop (+ hold 1)
                (append-frame frames (frame (+ blip-width -1 blip-trail) 1))
                (append colors
                        (frame-colors (+ blip-width -1 blip-trail) 1)))))))

(define-plugin
  "spinner-blips"
  "An orange firework that sweeps once each way"
  (let* ((palette (host/palette))
         (orange (cdr (assoc "orange" palette)))
         (shades (cdr (assoc "orangeShades" palette)))
         (inactive (cdr (assoc "orangeInactive" palette))))
    (set! trail-colors shades)
    (set! inactive-color inactive)
    (let* ((built (build))
           (frames (car built))
           (colors (cdr built)))
      (register-spinner! frames 80)
      (spinner-frame-colors! colors)
      (spinner-color! orange)
      #f)))
