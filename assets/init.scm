;;; intron's default extension file.
;;;
;;; This is R6RS, evaluated by scheme-rs in the live image. A comma line in the
;;; TUI evaluates here; a form that changes a registry is appended back to this
;;; file. The Guile intron that once shared this path is retired.

(import (rnrs) (intron host))

(define (intron-banner)
  (string-append "intron " (host/now)))

(register-command!
  "about"
  "show the running image"
  (lambda (_args)
    (string-append "intron in " (host/mode) " mode, cwd " (host/cwd))))

(register-status!
  "mode"
  2
  "left"
  (lambda () (string-append "[" (host/mode) "]")))

(register-prompt-section!
  "intron"
  60
  "This session is running inside intron. The comma REPL and the eval tool share the live Scheme image.")
