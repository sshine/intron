;;; Keep the working directory, and the current git branch, visible in the
;;; composer footer. Port of `session-location` from the OpenCode plugins.
;;;
;;; intron already puts the cwd in the top status row; this shows it next to the
;;; composer with the branch attached, the way OpenCode's footer does. The
;;; branch is refreshed at setup and after each run, not on every frame.

(define (trim-newline text)
  (let ((end (string-length text)))
    (let loop ((end end))
      (if (and (> end 0)
               (let ((ch (string-ref text (- end 1))))
                 (or (char=? ch #\newline) (char=? ch #\return))))
          (loop (- end 1))
          (substring text 0 end)))))

(define (current-label)
  (let ((branch (trim-newline (host/bash "git rev-parse --abbrev-ref HEAD 2>/dev/null"))))
    (if (string=? branch "")
        (host/cwd)
        (string-append (host/cwd) ":" branch))))

(define-plugin
  "session-location"
  "Keep the working directory and git branch visible above the composer"
  (let ((label (current-label)))
    (register-event!
      "run-end"
      (lambda (event)
        (set! label (current-label))))
    (register-event!
      "run-start"
      (lambda (event)
        (set! label (current-label))))
    (register-slot!
      "composer"
      "session-location"
      (lambda () label))
    (lambda () #f)))
