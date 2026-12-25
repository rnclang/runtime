; An argument file supplies a record. The display name is deliberately
; qualified to prove that binding follows the description, even when the
; help spelling and the runtime record name differ.
;
;   type Server:
;       hosts: list[string]
;       port: int? = 8080, from 1 to 65535
;       zone?: string
;   param server: Server
;   output: server

%field = type { ptr, i64 }
%record = type { ptr, i64, ptr, i64 }
%member = type { ptr, i64, ptr, i64, ptr, ptr }
%type = type { i64, ptr, ptr, ptr }
%param = type { ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, i64, i64, ptr, ptr, i64, i64, i64, ptr, i64 }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, ptr, i64 }

@server = private constant [6 x i8] c"server"
@display = private constant [10 x i8] c"app.Server"
@name = private constant [6 x i8] c"Server"
@hosts = private constant [5 x i8] c"hosts"
@port = private constant [4 x i8] c"port"
@zone = private constant [4 x i8] c"zone"
@default = private constant [4 x i8] c"8080"
@first = private constant i64 1
@last = private constant i64 65535

@fields = private constant [3 x %field] [
  %field { ptr @hosts, i64 5 },
  %field { ptr @port, i64 4 },
  %field { ptr @zone, i64 4 }
]
@record = private constant %record { ptr @name, i64 6, ptr @fields, i64 3 }

@type.int = private constant %type { i64 3, ptr null, ptr null, ptr null }
@type.string = private constant %type { i64 7, ptr null, ptr null, ptr null }
@type.hosts = private constant %type { i64 9, ptr @type.string, ptr null, ptr null }
@type.port = private constant %type { i64 1, ptr @type.int, ptr null, ptr null }
@members = private constant [3 x %member] [
  %member { ptr @type.hosts, i64 0, ptr null, i64 0, ptr null, ptr null },
  %member { ptr @type.port, i64 0, ptr @default, i64 4, ptr @first, ptr @last },
  %member { ptr @type.string, i64 1, ptr null, i64 0, ptr null, ptr null }
]
@type.server = private constant %type { i64 11, ptr null, ptr @record, ptr @members }

@param = private constant %param {
  ptr @server, i64 6, ptr @server, i64 6, ptr @type.server, ptr @display, i64 10,
  ptr null, i64 0, ptr null, i64 0, i64 0, i64 0, ptr null, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0
}
@program = private constant %program {
  ptr null, i64 0, ptr @param, i64 1, i64 1, ptr null, i64 0, ptr @output, ptr null, i64 0,
  ptr null, i64 0, ptr null, i64 0, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run(i32 %argc, ptr %argv, ptr @program)
  ret i32 %status
}

define internal i32 @output(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %server = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  call void @rcl_v_copy(ptr %server, ptr %out)
  ret i32 0
}
