;;; The smallest example of the generic history API: persist a note at each
;;; run boundary and from a command. It spends no model tokens and does not
;;; use the footer slot.
;;;
;;; A history note is stored in the session, scrolls with the transcript, is
;;; replayed after a restart and is never sent to the model. The TUI draws at
;;; most three rows (the accent title row plus two muted body rows).

(define (field alist key default)
  (let ((pair (assoc key alist)))
    (if pair (cdr pair) default)))

(define-plugin
  "history-notes"
  "Persist a short transcript note at each run boundary"
  (begin
    (register-event!
      "run-end"
      (lambda (event)
        (history/append!
          "Run"
          (string-append "The last run ended as "
                         (field event "outcome" "succeeded")))
        #f))
    (register-command!
      "note"
      "Append a persisted note to the transcript"
      (lambda (args)
        (if (string=? args "")
            "usage: /note <text>"
            (begin
              (history/append! "Note" args)
              "note appended"))))
    (lambda () #f)))
