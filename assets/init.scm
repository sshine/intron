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

(register-status-item!
  "below"
  "mode"
  "right"
  50
  (lambda () (string-append "[" (host/mode) "]")))

(register-prompt-section!
  "intron"
  60
  "This session is running inside intron. The comma REPL and the eval tool share the live Scheme image.")

;; Ergonomic forms. A quoted alist would quote the procedure, so these macros
;; build the alist with the procedure evaluated.
(define-syntax define-tool
  (syntax-rules ()
    ((_ name (key value) ...)
     (register-tool! name (list (cons 'key value) ...)))))

(define-syntax define-hook
  (syntax-rules ()
    ((_ name proc) (set-hook! name proc))))

(define-syntax define-command
  (syntax-rules ()
    ((_ name summary body ...)
     (register-command! name summary (lambda (args) body ...)))))

(register-key!
  "C-g"
  (lambda () "scheme key C-g ran"))

(register-pane!
  "hint"
  (lambda () (list ",expr for Scheme · /help for commands")))
