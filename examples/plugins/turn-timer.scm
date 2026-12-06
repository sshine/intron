;;; A live timer for the current run, shown above the composer.
;;;
;;; Port of `turn-timer` from the OpenCode plugins in
;;; ~/Projects/garden/agency. The start and end come from the event stream;
;;; the slot is sampled a few times a second, which is enough for a seconds
;;; readout.

(define (field alist key default)
  (let ((pair (assoc key alist)))
    (if pair (cdr pair) default)))

(define (pad2 value)
  (if (< value 10)
      (string-append "0" (number->string value))
      (number->string value)))

(define (duration millis)
  (let* ((total (exact (floor (/ millis 1000))))
         (hours (div total 3600))
         (minutes (div (mod total 3600) 60))
         (seconds (mod total 60)))
    (cond
      ((> hours 0)
       (string-append (number->string hours) "h " (pad2 minutes) "m"))
      ((> minutes 0)
       (string-append (number->string minutes) "m " (pad2 seconds) "s"))
      (else (string-append (number->string seconds) "s")))))

(define-plugin
  "turn-timer"
  "A live timer for the current turn, plus how long it took"
  (let ((started #f)
        (ended #f))
    (register-event!
      "run-start"
      (lambda (event)
        (set! started (host/millis))
        (set! ended #f)))
    (register-event!
      "run-end"
      (lambda (event)
        (set! ended (host/millis))))
    (register-status!
      "turn-timer"
      2
      "right"
      (lambda ()
        (if (not started)
            ""
            (let ((elapsed (- (if ended ended (host/millis)) started)))
              (string-append "⏱ " (duration elapsed))))))
    (lambda ()
      (set! started #f))))
