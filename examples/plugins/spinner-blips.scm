;;; A red Knight Rider blip: three sweeps left, then three sweeps right, with
;;; the trail fading from bright red at the head to dark red behind it.
;;;
;;; This is the default intron appearance and a worked example of a Scheme
;;; plugin. Remove it, or register a different spinner, to change the
;;; animation. The state is generated here rather than shipped as a long
;;; literal so the sweep logic stays readable.

(define blip-width 8)
(define blip-trail 6)
(define blip-blank 2)
(define blip-sweeps 3)
(define blip-cycle-hold 4)
(define trail-colors
  '("#ff4d3d" "#ff6b5a" "#dc3a2c" "#b02c23" "#7d1e18" "#4a110d"))
(define inactive-color "#3b0f0c")

(define (range count)
  (let loop ((index (- count 1)) (out '()))
    (if (< index 0)
        out
        (loop (- index 1) (cons index out)))))

(define (nth items index)
  (if (= index 0)
      (car items)
      (nth (cdr items) (- index 1))))

(define (frame head direction)
  (let loop ((cell 0) (out ""))
    (if (= cell blip-width)
        out
        (loop
          (+ cell 1)
          (string-append
            out
            (let scan ((distance 0))
              (cond
                ((= distance blip-trail) "⬝")
                ((= (- head (* direction distance)) cell) "■")
                (else (scan (+ distance 1))))))))))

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
  "A red Knight Rider blip that sweeps three times each way"
  (let* ((built (build))
         (frames (car built))
         (colors (cdr built)))
    (register-spinner! frames 40)
    (spinner-frame-colors! colors)
    (spinner-color! "#ff4d3d")
    #f))
